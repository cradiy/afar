//! Server-side window titlebar layout, Molon Prism rasterization, and pointer hits.

use resvg::tiny_skia::{
    Color, FillRule, LineCap, LineJoin, Paint, Path, PathBuilder, Pixmap, Rect, Stroke,
    Transform as SkiaTransform,
};
use smithay::{
    backend::{
        allocator::Fourcc,
        input::{ButtonState, InputTime},
        renderer::element::{
            Id, Kind,
            memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
        },
    },
    input::pointer::{CursorIcon, Focus, GrabStartData, MotionEvent, PointerGrab, PointerInnerHandle},
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel,
    utils::{Buffer, Logical, Physical, Point, Rectangle, SERIAL_COUNTER, Scale, Size, Transform},
};

use super::{
    AppearanceRenderer, State, WaylandServer, Window, WindowId,
    WindowMode, WindowModeAction, WindowOperation,
    desktop_icon::{resolve_custom_icon_argb, resolve_window_icon_argb},
    scene::SceneHit,
    text::rasterize_text_argb,
};

pub(super) const TOP_RESIZE_BAND: f64 = 4.0;
const TOP_RESIZE_CORNER: f64 = 14.0;
const DRAG_THRESHOLD: f64 = 4.0;
const DOUBLE_CLICK_MS: u64 = 400;
const DOUBLE_CLICK_DIST: f64 = 6.0;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum TitlebarTheme {
    #[default]
    Dark,
    Light,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum TitlebarButtonSide {
    Left,
    #[default]
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TitlebarButtonKind {
    Minimize,
    Maximize,
    Close,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum TitlebarButtonStyle {
    #[default]
    Symbols,
    TrafficLights,
    Minimal,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum TitlebarAlign {
    #[default]
    Center,
    Left,
    Right,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum TitlebarIconSource {
    #[default]
    Default,
    IconNameOrPath(String),
    Glyph(String),
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TitlebarButtonIcons {
    pub minimize: TitlebarIconSource,
    pub maximize: TitlebarIconSource,
    pub restore: TitlebarIconSource,
    pub close: TitlebarIconSource,
}

/// Straight (non-premultiplied) RGBA `[0.0 ..= 1.0]` color tokens for Afar titlebars.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TitlebarColors {
    pub background: [f32; 4],
    pub unfocused_background: [f32; 4],
    pub title: [f32; 4],
    pub unfocused_title: [f32; 4],
    pub divider: [f32; 4],
    pub button: [f32; 4],
    pub unfocused_button: [f32; 4],
    pub button_hover_bg: [f32; 4],
    pub button_press_bg: [f32; 4],
    pub close_hover_bg: [f32; 4],
    pub close_press_bg: [f32; 4],
    pub close_hover_fg: [f32; 4],
}

fn rgba_hex(rgb: u32, alpha: f32) -> [f32; 4] {
    [
        ((rgb >> 16) & 0xff) as f32 / 255.0,
        ((rgb >> 8) & 0xff) as f32 / 255.0,
        (rgb & 0xff) as f32 / 255.0,
        alpha,
    ]
}

impl TitlebarColors {
    /// Molon Prism dark theme colors.
    pub fn dark() -> Self {
        Self {
            background: rgba_hex(0x1a1d27, 0.95),
            unfocused_background: rgba_hex(0x141720, 0.92),
            title: rgba_hex(0xf1f4fb, 1.0),
            unfocused_title: rgba_hex(0x8f97aa, 1.0),
            divider: rgba_hex(0xffffff, 0.095),
            button: rgba_hex(0xd7deed, 1.0),
            unfocused_button: rgba_hex(0x7e879c, 1.0),
            button_hover_bg: rgba_hex(0xffffff, 0.10),
            button_press_bg: rgba_hex(0xffffff, 0.17),
            close_hover_bg: rgba_hex(0xe5484d, 1.0),
            close_press_bg: rgba_hex(0xc9383d, 1.0),
            close_hover_fg: rgba_hex(0xffffff, 1.0),
        }
    }

    /// Molon Prism light theme colors.
    pub fn light() -> Self {
        Self {
            background: rgba_hex(0xf5f6fa, 0.95),
            unfocused_background: rgba_hex(0xeceef5, 0.92),
            title: rgba_hex(0x181b24, 1.0),
            unfocused_title: rgba_hex(0x6e7689, 1.0),
            divider: rgba_hex(0x000000, 0.08),
            button: rgba_hex(0x2c3242, 1.0),
            unfocused_button: rgba_hex(0x7b8396, 1.0),
            button_hover_bg: rgba_hex(0x000000, 0.07),
            button_press_bg: rgba_hex(0x000000, 0.13),
            close_hover_bg: rgba_hex(0xe5484d, 1.0),
            close_press_bg: rgba_hex(0xc9383d, 1.0),
            close_hover_fg: rgba_hex(0xffffff, 1.0),
        }
    }

    pub fn for_theme(theme: TitlebarTheme) -> Self {
        match theme {
            TitlebarTheme::Dark => Self::dark(),
            TitlebarTheme::Light => Self::light(),
        }
    }
}

impl Default for TitlebarColors {
    fn default() -> Self {
        Self::dark()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TitlebarStyle {
    pub enabled: bool,
    pub height: i32,
    pub theme: TitlebarTheme,
    pub buttons_side: TitlebarButtonSide,
    pub buttons: Vec<TitlebarButtonKind>,
    pub button_style: TitlebarButtonStyle,
    pub title_align: TitlebarAlign,
    pub show_icon: bool,
    pub icons: TitlebarButtonIcons,
    pub colors: TitlebarColors,
}

impl Default for TitlebarStyle {
    fn default() -> Self {
        Self {
            enabled: true,
            height: 34,
            theme: TitlebarTheme::Dark,
            buttons_side: TitlebarButtonSide::Right,
            buttons: vec![
                TitlebarButtonKind::Minimize,
                TitlebarButtonKind::Maximize,
                TitlebarButtonKind::Close,
            ],
            button_style: TitlebarButtonStyle::Symbols,
            title_align: TitlebarAlign::Center,
            show_icon: true,
            icons: TitlebarButtonIcons::default(),
            colors: TitlebarColors::dark(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TitlebarPart {
    Resize(xdg_toplevel::ResizeEdge),
    Blank,
    Button(TitlebarButtonKind),
}

impl TitlebarPart {
    pub(super) fn hovered_button(self) -> Option<TitlebarButtonKind> {
        match self {
            Self::Button(kind) => Some(kind),
            _ => None,
        }
    }

    pub(super) fn cursor_icon(self) -> CursorIcon {
        match self {
            Self::Resize(xdg_toplevel::ResizeEdge::TopLeft) => CursorIcon::NwseResize,
            Self::Resize(xdg_toplevel::ResizeEdge::TopRight) => CursorIcon::NeswResize,
            Self::Resize(_) => CursorIcon::NsResize,
            Self::Blank | Self::Button(_) => CursorIcon::Default,
        }
    }
}

#[derive(Debug)]
pub(super) struct TitlebarLayout {
    pub buttons: Vec<(TitlebarButtonKind, Rectangle<f64, Logical>)>,
    pub icon_rect: Option<Rectangle<f64, Logical>>,
    pub title_rect: Rectangle<f64, Logical>,
}

pub(super) fn compute_layout(
    rect: Rectangle<f64, Logical>,
    style: &TitlebarStyle,
    _maximized: bool,
) -> TitlebarLayout {
    let pad_x = 8.0;
    let (btn_w, btn_h, btn_gap) = match style.button_style {
        TitlebarButtonStyle::TrafficLights => (20.0, 22.0, 2.0),
        TitlebarButtonStyle::Symbols | TitlebarButtonStyle::Minimal => (28.0, 24.0, 4.0),
    };
    let btn_y = rect.loc.y + (rect.size.h - btn_h) * 0.5;
    let max_cluster_w = (rect.size.w - pad_x * 2.0).max(0.0);
    let mut buttons = Vec::with_capacity(style.buttons.len());
    let count = style.buttons.len();
    let cluster_w = if count == 0 {
        0.0
    } else {
        count as f64 * btn_w + (count - 1) as f64 * btn_gap
    };

    if cluster_w <= max_cluster_w && count > 0 {
        let start_x = match style.buttons_side {
            TitlebarButtonSide::Left => rect.loc.x + pad_x,
            TitlebarButtonSide::Right => rect.loc.x + rect.size.w - pad_x - cluster_w,
        };
        for (i, &kind) in style.buttons.iter().enumerate() {
            let x = start_x + i as f64 * (btn_w + btn_gap);
            buttons.push((kind, Rectangle::new((x, btn_y).into(), (btn_w, btn_h).into())));
        }
    }

    let (mut left_edge, mut right_edge) = match style.buttons_side {
        TitlebarButtonSide::Left => (
            rect.loc.x + pad_x + if buttons.is_empty() { 0.0 } else { cluster_w + 8.0 },
            rect.loc.x + rect.size.w - pad_x,
        ),
        TitlebarButtonSide::Right => (
            rect.loc.x + pad_x,
            rect.loc.x + rect.size.w - pad_x - if buttons.is_empty() { 0.0 } else { cluster_w + 8.0 },
        ),
    };

    let icon_size = 16.0_f64.min((rect.size.h - 8.0).max(0.0));
    let icon_rect = if style.show_icon && icon_size >= 12.0 && (right_edge - left_edge) >= 48.0 {
        let ix = left_edge + 2.0;
        let iy = rect.loc.y + (rect.size.h - icon_size) * 0.5;
        left_edge = ix + icon_size + 8.0;
        Some(Rectangle::new((ix, iy).into(), (icon_size, icon_size).into()))
    } else {
        None
    };

    if right_edge < left_edge {
        right_edge = left_edge;
    }

    TitlebarLayout {
        buttons,
        icon_rect,
        title_rect: Rectangle::new(
            (left_edge, rect.loc.y).into(),
            ((right_edge - left_edge).max(0.0), rect.size.h).into(),
        ),
    }
}

pub(super) fn hit_test(
    rect: Rectangle<f64, Logical>,
    style: &TitlebarStyle,
    maximized: bool,
    point: Point<f64, Logical>,
) -> Option<TitlebarPart> {
    if !rect.contains(point) {
        return None;
    }
    if !maximized && point.y < rect.loc.y + TOP_RESIZE_BAND {
        let edge = if point.x < rect.loc.x + TOP_RESIZE_CORNER {
            xdg_toplevel::ResizeEdge::TopLeft
        } else if point.x >= rect.loc.x + rect.size.w - TOP_RESIZE_CORNER {
            xdg_toplevel::ResizeEdge::TopRight
        } else {
            xdg_toplevel::ResizeEdge::Top
        };
        return Some(TitlebarPart::Resize(edge));
    }
    let count = style.buttons.len();
    if count > 0 {
        let pad_x = 8.0;
        let (btn_w, btn_h, btn_gap) = match style.button_style {
            TitlebarButtonStyle::TrafficLights => (20.0, 22.0, 2.0),
            TitlebarButtonStyle::Symbols | TitlebarButtonStyle::Minimal => (28.0, 24.0, 4.0),
        };
        let cluster_w = count as f64 * btn_w + (count - 1) as f64 * btn_gap;
        let max_cluster_w = (rect.size.w - pad_x * 2.0).max(0.0);
        if cluster_w <= max_cluster_w {
            let (hit_y, hit_h) = if maximized {
                (rect.loc.y, rect.size.h)
            } else {
                (rect.loc.y + (rect.size.h - btn_h) * 0.5, btn_h)
            };
            if point.y >= hit_y && point.y < hit_y + hit_h {
                let start_x = match style.buttons_side {
                    TitlebarButtonSide::Left => rect.loc.x + pad_x,
                    TitlebarButtonSide::Right => rect.loc.x + rect.size.w - pad_x - cluster_w,
                };
                if point.x >= start_x && point.x < start_x + cluster_w {
                    let stride = btn_w + btn_gap;
                    let rel_x = point.x - start_x;
                    let idx = (rel_x / stride).floor() as usize;
                    if idx < count && (rel_x - idx as f64 * stride) < btn_w {
                        return Some(TitlebarPart::Button(style.buttons[idx]));
                    }
                }
            }
        }
    }
    Some(TitlebarPart::Blank)
}

#[derive(Clone, PartialEq)]
struct RenderKey {
    width_logical: i32,
    height_logical: i32,
    phys_w: i32,
    phys_h: i32,
    corner_radius: u32,
    title: Option<String>,
    app_id: Option<String>,
    icon_id: Option<u64>,
    focus_step: u8,
    maximized: bool,
    hovered_button: Option<TitlebarButtonKind>,
    pressed_button: Option<TitlebarButtonKind>,
    style_revision: u64,
}

pub(super) struct TitlebarCache {
    id: Id,
    commit: smithay::backend::renderer::utils::CommitCounter,
    key: RenderKey,
    buffer: MemoryRenderBuffer,
    logical_size: Size<i32, Logical>,
    phys_size: Size<i32, Buffer>,
}

impl std::fmt::Debug for TitlebarCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TitlebarCache")
            .field("logical_size", &self.logical_size)
            .finish_non_exhaustive()
    }
}

fn to_skia_color(c: [f32; 4]) -> Color {
    Color::from_rgba(
        c[0].clamp(0.0, 1.0),
        c[1].clamp(0.0, 1.0),
        c[2].clamp(0.0, 1.0),
        c[3].clamp(0.0, 1.0),
    )
    .unwrap_or(Color::TRANSPARENT)
}

fn to_u8_rgba(c: [f32; 4]) -> [u8; 4] {
    [
        (c[0].clamp(0.0, 1.0) * 255.0).round() as u8,
        (c[1].clamp(0.0, 1.0) * 255.0).round() as u8,
        (c[2].clamp(0.0, 1.0) * 255.0).round() as u8,
        (c[3].clamp(0.0, 1.0) * 255.0).round() as u8,
    ]
}

fn lerp_rgba(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

fn build_rounded_rect_path(rect: Rect, radius: f32) -> Option<Path> {
    let mut pb = PathBuilder::new();
    let r = radius
        .min(rect.width() * 0.5)
        .min(rect.height() * 0.5)
        .max(0.0);
    if r <= 0.1 {
        pb.push_rect(rect);
    } else {
        let x0 = rect.left();
        let y0 = rect.top();
        let x1 = rect.right();
        let y1 = rect.bottom();
        let k = r * 0.552_284_8;
        pb.move_to(x0 + r, y0);
        pb.line_to(x1 - r, y0);
        pb.cubic_to(x1 - r + k, y0, x1, y0 + r - k, x1, y0 + r);
        pb.line_to(x1, y1 - r);
        pb.cubic_to(x1, y1 - r + k, x1 - r + k, y1, x1 - r, y1);
        pb.line_to(x0 + r, y1);
        pb.cubic_to(x0 + r - k, y1, x0, y1 - r + k, x0, y1 - r);
        pb.line_to(x0, y0 + r);
        pb.cubic_to(x0, y0 + r - k, x0 + r - k, y0, x0 + r, y0);
        pb.close();
    }
    pb.finish()
}

fn fill_rounded_rect(pixmap: &mut Pixmap, rect: Rect, radius: f32, color: [f32; 4]) {
    if color[3] <= 0.0 || rect.width() <= 0.0 || rect.height() <= 0.0 {
        return;
    }
    if let Some(path) = build_rounded_rect_path(rect, radius) {
        let mut paint = Paint::default();
        paint.set_color(to_skia_color(color));
        paint.anti_alias = true;
        pixmap.fill_path(&path, &paint, FillRule::Winding, SkiaTransform::identity(), None);
    }
}

fn stroke_rounded_rect(
    pixmap: &mut Pixmap,
    rect: Rect,
    radius: f32,
    width: f32,
    color: [f32; 4],
) {
    if color[3] <= 0.0 || rect.width() <= 0.0 || rect.height() <= 0.0 {
        return;
    }
    if let Some(path) = build_rounded_rect_path(rect, radius) {
        let mut paint = Paint::default();
        paint.set_color(to_skia_color(color));
        paint.anti_alias = true;
        let stroke = Stroke {
            width,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, SkiaTransform::identity(), None);
    }
}

fn fill_circle(pixmap: &mut Pixmap, cx: f32, cy: f32, r: f32, color: [f32; 4]) {
    if color[3] <= 0.0 || r <= 0.0 {
        return;
    }
    if let Some(path) = PathBuilder::from_circle(cx, cy, r) {
        let mut paint = Paint::default();
        paint.set_color(to_skia_color(color));
        paint.anti_alias = true;
        pixmap.fill_path(&path, &paint, FillRule::Winding, SkiaTransform::identity(), None);
    }
}

fn stroke_circle(pixmap: &mut Pixmap, cx: f32, cy: f32, r: f32, width: f32, color: [f32; 4]) {
    if color[3] <= 0.0 || r <= 0.0 || width <= 0.0 {
        return;
    }
    if let Some(path) = PathBuilder::from_circle(cx, cy, r) {
        let mut paint = Paint::default();
        paint.set_color(to_skia_color(color));
        paint.anti_alias = true;
        let stroke = Stroke {
            width,
            ..Default::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, SkiaTransform::identity(), None);
    }
}

fn snap_stroke_coord(coord: f32, stroke_w: f32) -> f32 {
    if (stroke_w.round() as i32) % 2 == 1 {
        coord.floor() + 0.5
    } else {
        coord.round()
    }
}

fn stroke_line(pixmap: &mut Pixmap, x0: f32, y0: f32, x1: f32, y1: f32, width: f32, color: [f32; 4]) {
    let mut pb = PathBuilder::new();
    pb.move_to(x0, y0);
    pb.line_to(x1, y1);
    if let Some(path) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color(to_skia_color(color));
        paint.anti_alias = true;
        let stroke = Stroke {
            width,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, SkiaTransform::identity(), None);
    }
}

fn blit_argb_over_rgba_pixmap(
    pixmap: &mut Pixmap,
    src_argb: &[u8],
    src_w: i32,
    src_h: i32,
    dst_x: i32,
    dst_y: i32,
) {
    let dst_w = pixmap.width() as i32;
    let dst_h = pixmap.height() as i32;
    let dst = pixmap.data_mut();
    for sy in 0..src_h {
        let dy = dst_y + sy;
        if dy < 0 || dy >= dst_h {
            continue;
        }
        for sx in 0..src_w {
            let dx = dst_x + sx;
            if dx < 0 || dx >= dst_w {
                continue;
            }
            let s_idx = ((sy * src_w + sx) * 4) as usize;
            let word = u32::from_ne_bytes(src_argb[s_idx..s_idx + 4].try_into().unwrap());
            let sa = ((word >> 24) & 0xff) as u16;
            if sa == 0 {
                continue;
            }
            let sr = ((word >> 16) & 0xff) as u16;
            let sg = ((word >> 8) & 0xff) as u16;
            let sb = (word & 0xff) as u16;
            let inv = 255 - sa;
            let d_idx = ((dy * dst_w + dx) * 4) as usize;
            if sa == 255 {
                dst[d_idx] = sr as u8;
                dst[d_idx + 1] = sg as u8;
                dst[d_idx + 2] = sb as u8;
                dst[d_idx + 3] = 255;
            } else {
                dst[d_idx] = (sr + (u16::from(dst[d_idx]) * inv + 127) / 255).min(255) as u8;
                dst[d_idx + 1] = (sg + (u16::from(dst[d_idx + 1]) * inv + 127) / 255).min(255) as u8;
                dst[d_idx + 2] = (sb + (u16::from(dst[d_idx + 2]) * inv + 127) / 255).min(255) as u8;
                dst[d_idx + 3] = (sa + (u16::from(dst[d_idx + 3]) * inv + 127) / 255).min(255) as u8;
            }
        }
    }
}

#[derive(Clone, Copy)]
struct SymbolGeometry {
    cx: f32,
    cy: f32,
    scale: f32,
}

fn draw_default_button_symbol(
    pixmap: &mut Pixmap,
    kind: TitlebarButtonKind,
    maximized: bool,
    geom: SymbolGeometry,
    color: [f32; 4],
) {
    let stroke_w = (1.3 * geom.scale).max(1.1);
    let size = (9.5 * geom.scale).round().max(8.0);
    let half = size * 0.5;
    match kind {
        TitlebarButtonKind::Minimize => {
            let y = snap_stroke_coord(geom.cy, stroke_w);
            let x0 = (geom.cx - half).round();
            let x1 = (geom.cx + half).round();
            stroke_line(pixmap, x0, y, x1, y, stroke_w, color);
        }
        TitlebarButtonKind::Maximize if !maximized => {
            let x0 = snap_stroke_coord(geom.cx - half, stroke_w);
            let y0 = snap_stroke_coord(geom.cy - half, stroke_w);
            let x1 = snap_stroke_coord(geom.cx + half, stroke_w);
            let y1 = snap_stroke_coord(geom.cy + half, stroke_w);
            let w = (x1 - x0).max(2.0);
            let h = (y1 - y0).max(2.0);
            if let Some(rect) = Rect::from_xywh(x0, y0, w, h) {
                let r = (2.0 * geom.scale).clamp(1.5, w.min(h) * 0.32);
                stroke_rounded_rect(pixmap, rect, r, stroke_w, color);
            }
        }
        TitlebarButtonKind::Maximize => {
            let offset = (2.2 * geom.scale).round().max(2.0);
            let fx0 = snap_stroke_coord(geom.cx - half, stroke_w);
            let fy1 = snap_stroke_coord(geom.cy + half, stroke_w);
            let bx1 = snap_stroke_coord(geom.cx + half, stroke_w);
            let by0 = snap_stroke_coord(geom.cy - half, stroke_w);
            let fx1 = (bx1 - offset).max(fx0 + 4.0);
            let fy0 = (by0 + offset).min(fy1 - 4.0);
            let fw = (fx1 - fx0).max(4.0);
            let fh = (fy1 - fy0).max(4.0);
            if let Some(front) = Rect::from_xywh(fx0, fy0, fw, fh) {
                let r_front = (1.6 * geom.scale).clamp(1.2, fw.min(fh) * 0.3);
                stroke_rounded_rect(pixmap, front, r_front, stroke_w, color);
            }

            // Draw only the exposed top-right rounded corner of the rear window.
            let stem = (2.0 * geom.scale).clamp(1.5, offset + 1.0);
            let r_back = (1.8 * geom.scale).clamp(1.2, (bx1 - fx0).min(fy1 - by0) * 0.3);
            let start_x = (fx0 + stem).min(bx1 - r_back);
            let end_y = (fy1 - stem).max(by0 + r_back);
            let k = r_back * 0.552_284_8;
            let mut pb = PathBuilder::new();
            pb.move_to(start_x, by0);
            pb.line_to(bx1 - r_back, by0);
            pb.cubic_to(bx1 - r_back + k, by0, bx1, by0 + r_back - k, bx1, by0 + r_back);
            pb.line_to(bx1, end_y);
            if let Some(path) = pb.finish() {
                let mut paint = Paint::default();
                paint.set_color(to_skia_color(color));
                paint.anti_alias = true;
                let stroke = Stroke {
                    width: stroke_w,
                    line_cap: LineCap::Round,
                    line_join: LineJoin::Round,
                    ..Default::default()
                };
                pixmap.stroke_path(&path, &paint, &stroke, SkiaTransform::identity(), None);
            }
        }
        TitlebarButtonKind::Close => {
            let arm = (half * 0.90).max(3.5);
            let cx = geom.cx.round();
            let cy = geom.cy.round();
            stroke_line(pixmap, cx - arm, cy - arm, cx + arm, cy + arm, stroke_w, color);
            stroke_line(pixmap, cx + arm, cy - arm, cx - arm, cy + arm, stroke_w, color);
        }
    }
}

fn draw_traffic_light_symbol(
    pixmap: &mut Pixmap,
    kind: TitlebarButtonKind,
    maximized: bool,
    geom: SymbolGeometry,
    color: [f32; 4],
) {
    let stroke_w = (1.25 * geom.scale).max(1.0);
    match kind {
        TitlebarButtonKind::Minimize => {
            let u = 2.9 * geom.scale;
            let y = snap_stroke_coord(geom.cy, stroke_w);
            stroke_line(pixmap, geom.cx - u, y, geom.cx + u, y, stroke_w, color);
        }
        TitlebarButtonKind::Close => {
            let u = 2.4 * geom.scale;
            stroke_line(
                pixmap,
                geom.cx - u,
                geom.cy - u,
                geom.cx + u,
                geom.cy + u,
                stroke_w,
                color,
            );
            stroke_line(
                pixmap,
                geom.cx + u,
                geom.cy - u,
                geom.cx - u,
                geom.cy + u,
                stroke_w,
                color,
            );
        }
        TitlebarButtonKind::Maximize => {
            let edge = 2.5 * geom.scale;
            let arm = 2.2 * geom.scale;
            let mut pb = PathBuilder::new();
            if !maximized {
                // Top-right corner chevron pointing outward.
                pb.move_to(geom.cx + edge - arm, geom.cy - edge);
                pb.line_to(geom.cx + edge, geom.cy - edge);
                pb.line_to(geom.cx + edge, geom.cy - edge + arm);
                // Bottom-left corner chevron pointing outward.
                pb.move_to(geom.cx - edge + arm, geom.cy + edge);
                pb.line_to(geom.cx - edge, geom.cy + edge);
                pb.line_to(geom.cx - edge, geom.cy + edge - arm);
            } else {
                // Opposing chevrons pointing inward toward center for restore.
                let tip = 0.6 * geom.scale;
                pb.move_to(geom.cx + tip + arm, geom.cy - tip);
                pb.line_to(geom.cx + tip, geom.cy - tip);
                pb.line_to(geom.cx + tip, geom.cy - tip - arm);
                pb.move_to(geom.cx - tip - arm, geom.cy + tip);
                pb.line_to(geom.cx - tip, geom.cy + tip);
                pb.line_to(geom.cx - tip, geom.cy + tip + arm);
            }
            if let Some(path) = pb.finish() {
                let mut paint = Paint::default();
                paint.set_color(to_skia_color(color));
                paint.anti_alias = true;
                let stroke = Stroke {
                    width: stroke_w,
                    line_cap: LineCap::Round,
                    line_join: LineJoin::Round,
                    ..Default::default()
                };
                pixmap.stroke_path(&path, &paint, &stroke, SkiaTransform::identity(), None);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn rasterize_titlebar(
    style: &TitlebarStyle,
    logical_size: Size<i32, Logical>,
    phys_size: Size<i32, Physical>,
    scale: Scale<f64>,
    corner_radius: u32,
    title: Option<&str>,
    icon_argb: Option<(u32, u32, &[u8])>,
    focus_weight: f32,
    maximized: bool,
    hovered_button: Option<TitlebarButtonKind>,
    pressed_button: Option<TitlebarButtonKind>,
) -> Vec<u8> {
    let focus_weight = focus_weight.clamp(0.0, 1.0);
    let pw = phys_size.w.max(1) as u32;
    let ph = phys_size.h.max(1) as u32;
    let sx = f64::from(pw) / f64::from(logical_size.w.max(1));
    let sy = f64::from(ph) / f64::from(logical_size.h.max(1));
    let density = scale.x.max(scale.y).max(0.5);

    let mut pixmap = Pixmap::new(pw, ph).expect("titlebar pixmap size is bounded");
    let bg = lerp_rgba(
        style.colors.unfocused_background,
        style.colors.background,
        focus_weight,
    );
    pixmap.fill(to_skia_color(bg));

    // Bottom 1px hairline divider cleanly separating Afar chrome from client surface.
    let div = style.colors.divider;
    if div[3] > 0.0 && ph >= 2 {
        let div_h = 1.0_f32.max((sy as f32 * 0.6).round());
        if let Some(div_rect) = Rect::from_xywh(0.0, ph as f32 - div_h, pw as f32, div_h) {
            let mut paint = Paint::default();
            paint.set_color(to_skia_color(div));
            pixmap.fill_rect(div_rect, &paint, SkiaTransform::identity(), None);
        }
    }

    let layout = compute_layout(
        Rectangle::from_size(logical_size.to_f64()),
        style,
        maximized,
    );

    // Optional application icon.
    if let (Some(icon_rect), Some((iw, ih, argb))) = (layout.icon_rect, icon_argb) {
        let dx = (icon_rect.loc.x * sx).round() as i32
            + (((icon_rect.size.w * sx).round() as i32 - iw as i32) / 2);
        let dy = (icon_rect.loc.y * sy).round() as i32
            + (((icon_rect.size.h * sy).round() as i32 - ih as i32) / 2);
        blit_argb_over_rgba_pixmap(&mut pixmap, argb, iw as i32, ih as i32, dx, dy);
    }

    // Window title text.
    if let Some(title_str) = title.map(str::trim).filter(|s| !s.is_empty())
        && layout.title_rect.size.w >= 16.0
    {
        let title_rgba = to_u8_rgba(lerp_rgba(
            style.colors.unfocused_title,
            style.colors.title,
            focus_weight,
        ));
        let safe_w = layout.title_rect.size.w.floor() as i32;
        if let Some((_, tw, th, argb)) = rasterize_text_argb(
            title_str,
            safe_w,
            logical_size.h,
            13.0,
            density,
            title_rgba,
        ) {
            let safe_left = (layout.title_rect.loc.x * sx).round() as i32;
            let safe_right = ((layout.title_rect.loc.x + layout.title_rect.size.w) * sx).round() as i32;
            let dx = match style.title_align {
                TitlebarAlign::Center => {
                    let ideal = (pw as i32 - tw) / 2;
                    ideal.clamp(safe_left, (safe_right - tw).max(safe_left))
                }
                TitlebarAlign::Left => safe_left,
                TitlebarAlign::Right => (safe_right - tw).max(safe_left),
            };
            let dy = (ph as i32 - th) / 2;
            blit_argb_over_rgba_pixmap(&mut pixmap, &argb, tw, th, dx, dy);
        }
    }

    // Control buttons.
    let traffic_hovered = style.button_style == TitlebarButtonStyle::TrafficLights
        && (hovered_button.is_some() || pressed_button.is_some());
    for (kind, btn_rect) in layout.buttons {
        let hovered = hovered_button == Some(kind);
        let pressed = pressed_button == Some(kind);
        let cx = ((btn_rect.loc.x + btn_rect.size.w * 0.5) * sx) as f32;
        let cy = ((btn_rect.loc.y + btn_rect.size.h * 0.5) * sy) as f32;
        let bw = (btn_rect.size.w * sx) as f32;
        let bh = (btn_rect.size.h * sy) as f32;

        let icon_source = match kind {
            TitlebarButtonKind::Minimize => &style.icons.minimize,
            TitlebarButtonKind::Maximize => {
                if maximized {
                    &style.icons.restore
                } else {
                    &style.icons.maximize
                }
            }
            TitlebarButtonKind::Close => &style.icons.close,
        };

        let mut fg = lerp_rgba(
            style.colors.unfocused_button,
            style.colors.button,
            focus_weight,
        );

        match style.button_style {
            TitlebarButtonStyle::Symbols => {
                let bg_pill = match (kind, pressed, hovered) {
                    (TitlebarButtonKind::Close, true, _) => style.colors.close_press_bg,
                    (TitlebarButtonKind::Close, false, true) => style.colors.close_hover_bg,
                    (_, true, _) => style.colors.button_press_bg,
                    (_, false, true) => style.colors.button_hover_bg,
                    _ => [0.0; 4],
                };
                if kind == TitlebarButtonKind::Close && (hovered || pressed) {
                    fg = style.colors.close_hover_fg;
                }
                if bg_pill[3] > 0.0
                    && let Some(pill) =
                        Rect::from_xywh(cx - bw * 0.5, cy - bh * 0.5, bw, bh)
                {
                    fill_rounded_rect(&mut pixmap, pill, 6.0 * sy as f32, bg_pill);
                }
            }
            TitlebarButtonStyle::Minimal => {
                let bg_circle = match (kind, pressed, hovered) {
                    (TitlebarButtonKind::Close, true, _) => style.colors.close_press_bg,
                    (TitlebarButtonKind::Close, false, true) => style.colors.close_hover_bg,
                    (_, true, _) => style.colors.button_press_bg,
                    (_, false, true) => style.colors.button_hover_bg,
                    _ => [0.0; 4],
                };
                if kind == TitlebarButtonKind::Close && (hovered || pressed) {
                    fg = style.colors.close_hover_fg;
                }
                if bg_circle[3] > 0.0 {
                    fill_circle(&mut pixmap, cx, cy, (bw.min(bh)) * 0.45, bg_circle);
                }
            }
            TitlebarButtonStyle::TrafficLights => {
                let active_dot = match kind {
                    TitlebarButtonKind::Close => rgba_hex(0xff5f57, if pressed { 0.85 } else { 1.0 }),
                    TitlebarButtonKind::Minimize => rgba_hex(0xfebc2e, if pressed { 0.85 } else { 1.0 }),
                    TitlebarButtonKind::Maximize => rgba_hex(0x28c840, if pressed { 0.85 } else { 1.0 }),
                };
                let dot = if hovered || pressed {
                    active_dot
                } else {
                    lerp_rgba(rgba_hex(0x6b7280, 0.45), active_dot, focus_weight)
                };
                let dot_r = 6.0 * (sx.min(sy) as f32);
                fill_circle(&mut pixmap, cx, cy, dot_r, dot);
                stroke_circle(
                    &mut pixmap,
                    cx,
                    cy,
                    dot_r,
                    (0.75 * sx.min(sy) as f32).max(0.6),
                    rgba_hex(0x000000, 0.16),
                );
                fg = [0.12, 0.12, 0.14, if traffic_hovered { 0.92 } else { 0.0 }];
            }
        }

        if fg[3] > 0.0 {
            let button_scale = sx.min(sy) as f32;
            let icon_px = ((12.0 * sx.min(sy)).round() as u32).clamp(10, 48);
            let fg_u8 = to_u8_rgba(fg);
            let geom = SymbolGeometry {
                cx,
                cy,
                scale: button_scale,
            };
            match icon_source {
                TitlebarIconSource::Default => {
                    if style.button_style == TitlebarButtonStyle::TrafficLights {
                        draw_traffic_light_symbol(&mut pixmap, kind, maximized, geom, fg);
                    } else {
                        draw_default_button_symbol(&mut pixmap, kind, maximized, geom, fg);
                    }
                }
                TitlebarIconSource::IconNameOrPath(spec) => {
                    if let Some((iw, ih, argb)) = resolve_custom_icon_argb(spec, icon_px, Some(fg_u8)) {
                        blit_argb_over_rgba_pixmap(
                            &mut pixmap,
                            &argb,
                            iw as i32,
                            ih as i32,
                            cx.round() as i32 - iw as i32 / 2,
                            cy.round() as i32 - ih as i32 / 2,
                        );
                    } else {
                        draw_default_button_symbol(&mut pixmap, kind, maximized, geom, fg);
                    }
                }
                TitlebarIconSource::Glyph(glyph) => {
                    if let Some((_, gw, gh, argb)) = rasterize_text_argb(
                        glyph,
                        btn_rect.size.w.round() as i32,
                        btn_rect.size.h.round() as i32,
                        12.0,
                        density,
                        fg_u8,
                    ) {
                        blit_argb_over_rgba_pixmap(
                            &mut pixmap,
                            &argb,
                            gw,
                            gh,
                            cx.round() as i32 - gw / 2,
                            cy.round() as i32 - gh / 2,
                        );
                    }
                }
            }
        }
    }

    // Apply exact top-corner SDF rounding matching `appearance::Shape::coverage`.
    let r = if maximized || corner_radius == 0 {
        0.0
    } else {
        f64::from(corner_radius)
            .min(f64::from(logical_size.w) * 0.5)
            .min(f64::from(logical_size.h))
    };
    let data = pixmap.data_mut();
    if r > 0.0 {
        let rx = r * sx;
        let ry = r * sy;
        let max_py = (ry.ceil() as u32 + 1).min(ph);
        let max_px = (rx.ceil() as u32 + 1).min(pw);
        let min_s = sx.min(sy);
        for py in 0..max_py {
            let ly = (f64::from(py) + 0.5) / sy;
            if ly >= r {
                continue;
            }
            for px in 0..max_px {
                // Top-left corner
                let lx = (f64::from(px) + 0.5) / sx;
                if lx < r {
                    let dist = (r - lx).hypot(r - ly) - r;
                    let cov = (0.5 - dist * min_s).clamp(0.0, 1.0) as f32;
                    let idx = ((py * pw + px) * 4) as usize;
                    for c in 0..4 {
                        data[idx + c] = (f32::from(data[idx + c]) * cov).round() as u8;
                    }
                }
                // Top-right corner
                let rx_px = pw - 1 - px;
                if rx_px >= max_px || px < rx_px {
                    let lx_right = f64::from(logical_size.w) - (f64::from(rx_px) + 0.5) / sx;
                    if lx_right < r {
                        let dist = (r - lx_right).hypot(r - ly) - r;
                        let cov = (0.5 - dist * min_s).clamp(0.0, 1.0) as f32;
                        let idx = ((py * pw + rx_px) * 4) as usize;
                        for c in 0..4 {
                            data[idx + c] = (f32::from(data[idx + c]) * cov).round() as u8;
                        }
                    }
                }
            }
        }
    }

    // Convert premultiplied [R, G, B, A] -> native Argb8888.
    let mut out = Vec::with_capacity(data.len());
    for px in data.as_chunks::<4>().0 {
        let word = (u32::from(px[3]) << 24)
            | (u32::from(px[0]) << 16)
            | (u32::from(px[1]) << 8)
            | u32::from(px[2]);
        out.extend_from_slice(&word.to_ne_bytes());
    }
    out
}

impl Window {
    pub(super) fn titlebar_logical_rect(&self) -> Option<Rectangle<f64, Logical>> {
        if self.titlebar_height <= 0 || self.location.is_none() || !self.mapped || self.is_minimized() {
            return None;
        }
        let loc = self.visual_location();
        let outer = self.displayed_size()?;
        let bar_h = f64::from(self.titlebar_height) * self.content_scale().y;
        Some(Rectangle::new(loc, (outer.w, bar_h).into()))
    }
}

impl WaylandServer {
    /// Update compositor fallback titlebar appearance and trigger re-layout/repaint.
    pub fn set_titlebar_style(&mut self, mut style: TitlebarStyle) {
        style.height = style.height.clamp(20, 64);
        if self.state.titlebar_style == style {
            return;
        }
        self.state.titlebar_style = style;
        self.state.titlebar_style_revision = self.state.titlebar_style_revision.wrapping_add(1);
        self.state.refresh_all_decorations();
    }

    /// Consume a pointer press hitting a window titlebar (move/resize/buttons/double-click).
    pub fn titlebar_press(&mut self, button: u32, time: InputTime) -> bool {
        if self.state.session_lock.active()
            || !self.state.pointer_present
            || self.state.pointer_grabbed()
            || self.state.touch_grabbed()
            || self.state.interaction.is_some()
        {
            return false;
        }
        let location = self.state.pointer.current_location();
        let Some(SceneHit::Titlebar { window, part }) =
            self.state.scene_hit(location, None, false).0
        else {
            return false;
        };

        self.activate_window(&window);
        self.raise_window(&window);

        if button == 0x112 && part == TitlebarPart::Blank {
            self.state.last_titlebar_click = None;
            let _ = self.execute_window_operation(&window, WindowOperation::SetMinimized(true));
            return true;
        }
        if button != 0x110 {
            return true;
        }

        match part {
            TitlebarPart::Resize(edge) => {
                self.state.last_titlebar_click = None;
                if self
                    .state
                    .begin_titlebar_interaction(&window, button, location, time, Some(edge))
                    .is_ok()
                {
                    self.pointer_button(button, ButtonState::Pressed, time);
                }
            }
            TitlebarPart::Button(kind) => {
                self.state.last_titlebar_click = None;
                self.state.titlebar_press = Some(TitlebarPress::Button {
                    window: window.clone(),
                    kind,
                    inside: true,
                });
                let serial = SERIAL_COUNTER.next_serial();
                self.state.pointer.clone().set_grab(
                    &mut self.state,
                    TitlebarGrab {
                        start: GrabStartData {
                            focus: None,
                            button,
                            location,
                        },
                        mode: TitlebarGrabMode::Button {
                            window,
                            kind,
                        },
                    },
                    serial,
                    Focus::Clear,
                );
                self.state.pointer.clone().frame(&mut self.state);
                self.state.output_update = true;
                self.pointer_button(button, ButtonState::Pressed, time);
            }
            TitlebarPart::Blank => {
                let now = std::time::Instant::now();
                let is_double = self.state.last_titlebar_click.as_ref().is_some_and(
                    |(prev_win, prev_time, prev_pos)| {
                        *prev_win == window
                            && now.duration_since(*prev_time).as_millis() <= u128::from(DOUBLE_CLICK_MS)
                            && (*prev_pos - location).x.abs().max((*prev_pos - location).y.abs())
                                <= DOUBLE_CLICK_DIST
                    },
                );
                if is_double {
                    self.state.last_titlebar_click = None;
                    let _ = self.change_window_mode(&window, WindowModeAction::ToggleMaximize);
                } else {
                    self.state.last_titlebar_click = Some((window.clone(), now, location));
        self.state.titlebar_press = Some(TitlebarPress::DragPending {
                        window: window.clone(),
                    });
                    let serial = SERIAL_COUNTER.next_serial();
                    self.state.pointer.clone().set_grab(
                        &mut self.state,
                        TitlebarGrab {
                            start: GrabStartData {
                                focus: None,
                                button,
                                location,
                            },
                            mode: TitlebarGrabMode::DragPending {
                                window,
                                start: location,
                                time,
                            },
                        },
                        serial,
                        Focus::Clear,
                    );
                    self.state.pointer.clone().frame(&mut self.state);
                    self.pointer_button(button, ButtonState::Pressed, time);
                }
            }
        }
        true
    }

    pub(super) fn drain_pending_titlebar_action(&mut self) {
        let Some(action) = self.state.pending_titlebar_action.take() else {
            return;
        };
        match action {
            PendingTitlebarAction::PromoteDrag {
                window,
                button,
                start,
                current,
                time,
            } => {
                self.state.titlebar_press = None;
                self.state
                    .pointer
                    .clone()
                    .unset_grab(&mut self.state, SERIAL_COUNTER.next_serial(), time);
                if self
                    .state
                    .begin_titlebar_interaction(&window, button, start, time, None)
                    .is_ok()
                {
                    self.state.interaction_motion(current);
                }
            }
            PendingTitlebarAction::ButtonClick { window, kind } => {
                let op = match kind {
                    TitlebarButtonKind::Minimize => WindowOperation::SetMinimized(true),
                    TitlebarButtonKind::Maximize => {
                        WindowOperation::SetMode(WindowModeAction::ToggleMaximize)
                    }
                    TitlebarButtonKind::Close => WindowOperation::Close,
                };
                let _ = self.execute_window_operation(&window, op);
            }
        }
    }
}

#[derive(Debug, Clone)]
pub(super) enum TitlebarPress {
    Button {
        window: WindowId,
        kind: TitlebarButtonKind,
        inside: bool,
    },
    DragPending {
        window: WindowId,
    },
}

#[derive(Debug)]
pub(super) enum PendingTitlebarAction {
    PromoteDrag {
        window: WindowId,
        button: u32,
        start: Point<f64, Logical>,
        current: Point<f64, Logical>,
        time: InputTime,
    },
    ButtonClick {
        window: WindowId,
        kind: TitlebarButtonKind,
    },
}

enum TitlebarGrabMode {
    Button {
        window: WindowId,
        kind: TitlebarButtonKind,
    },
    DragPending {
        window: WindowId,
        start: Point<f64, Logical>,
        time: InputTime,
    },
}

struct TitlebarGrab {
    start: GrabStartData<State>,
    mode: TitlebarGrabMode,
}

impl PointerGrab<State> for TitlebarGrab {
    // Must not access `data.pointer` or `data.scene_hit` while Smithay holds
    // the pointer mutex; queue follow-up actions in `pending_titlebar_action`.
    fn motion(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        _: Option<(super::WlSurface, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        match &mut self.mode {
            TitlebarGrabMode::Button { window, kind } => {
                let inside = data
                    .windows
                    .get(&window.surface)
                    .filter(|w| w.id == *window)
                    .and_then(|w| {
                        let rect = w.titlebar_logical_rect()?;
                        hit_test(
                            rect,
                            &data.titlebar_style,
                            w.mode() == WindowMode::Maximized,
                            event.location,
                        )
                    })
                    == Some(TitlebarPart::Button(*kind));
                if let Some(TitlebarPress::Button { inside: slot, .. }) = &mut data.titlebar_press
                    && *slot != inside
                {
                    *slot = inside;
                    data.output_update = true;
                }
                let next_hover = inside.then(|| (window.clone(), TitlebarPart::Button(*kind)));
                data.set_hovered_titlebar(next_hover);
                handle.motion(data, None, event);
            }
            TitlebarGrabMode::DragPending { window, start, time } => {
                let delta = event.location - *start;
                if delta.x.abs().max(delta.y.abs()) >= DRAG_THRESHOLD
                    && data.pending_titlebar_action.is_none()
                {
                    data.pending_titlebar_action = Some(PendingTitlebarAction::PromoteDrag {
                        window: window.clone(),
                        button: self.start.button,
                        start: *start,
                        current: event.location,
                        time: *time,
                    });
                }
                handle.motion(data, None, event);
            }
        }
    }

    fn relative_motion(
        &mut self,
        _: &mut State,
        _: &mut PointerInnerHandle<'_, State>,
        _: Option<(super::WlSurface, Point<f64, Logical>)>,
        _: &smithay::input::pointer::RelativeMotionEvent,
    ) {
    }

    fn button(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &smithay::input::pointer::ButtonEvent,
    ) {
        if event.button == self.start.button && event.state == ButtonState::Released {
            if let TitlebarGrabMode::Button { window, kind } = &self.mode
                && matches!(
                    data.titlebar_press,
                    Some(TitlebarPress::Button { inside: true, .. })
                )
            {
                data.pending_titlebar_action = Some(PendingTitlebarAction::ButtonClick {
                    window: window.clone(),
                    kind: *kind,
                });
            }
            data.titlebar_press = None;
            data.output_update = true;
            handle.unset_grab(self, data, event.serial, event.time, false);
        }
    }

    fn axis(&mut self, _: &mut State, _: &mut PointerInnerHandle<'_, State>, _: smithay::input::pointer::AxisFrame) {}

    fn frame(&mut self, data: &mut State, handle: &mut PointerInnerHandle<'_, State>) {
        handle.frame(data);
    }

    fn start_data(&self) -> &GrabStartData<State> {
        &self.start
    }

    fn unset(&mut self, data: &mut State) {
        data.titlebar_press = None;
        data.output_update = true;
    }

    fn gesture_swipe_begin(&mut self, _: &mut State, _: &mut PointerInnerHandle<'_, State>, _: &smithay::input::pointer::GestureSwipeBeginEvent) {}
    fn gesture_swipe_update(&mut self, _: &mut State, _: &mut PointerInnerHandle<'_, State>, _: &smithay::input::pointer::GestureSwipeUpdateEvent) {}
    fn gesture_swipe_end(&mut self, _: &mut State, _: &mut PointerInnerHandle<'_, State>, _: &smithay::input::pointer::GestureSwipeEndEvent) {}
    fn gesture_pinch_begin(&mut self, _: &mut State, _: &mut PointerInnerHandle<'_, State>, _: &smithay::input::pointer::GesturePinchBeginEvent) {}
    fn gesture_pinch_update(&mut self, _: &mut State, _: &mut PointerInnerHandle<'_, State>, _: &smithay::input::pointer::GesturePinchUpdateEvent) {}
    fn gesture_pinch_end(&mut self, _: &mut State, _: &mut PointerInnerHandle<'_, State>, _: &smithay::input::pointer::GesturePinchEndEvent) {}
    fn gesture_hold_begin(&mut self, _: &mut State, _: &mut PointerInnerHandle<'_, State>, _: &smithay::input::pointer::GestureHoldBeginEvent) {}
    fn gesture_hold_end(&mut self, _: &mut State, _: &mut PointerInnerHandle<'_, State>, _: &smithay::input::pointer::GestureHoldEndEvent) {}
}

pub(super) struct TitlebarRenderParams {
    pub(super) location: Point<f64, Physical>,
    pub(super) resize: Scale<f64>,
    pub(super) scale: Scale<f64>,
    pub(super) opacity: f32,
    pub(super) corner_radius: u32,
}

impl State {
    pub(super) fn set_hovered_titlebar(&mut self, next: Option<(WindowId, TitlebarPart)>) {
        if self.hovered_titlebar != next {
            self.hovered_titlebar = next;
            self.output_update = true;
        }
    }

    pub(super) fn clear_window_titlebar_state(&mut self, id: &WindowId) {
        if self
            .hovered_titlebar
            .as_ref()
            .is_some_and(|(win, _)| win == id)
        {
            self.hovered_titlebar = None;
        }
        if self
            .last_titlebar_click
            .as_ref()
            .is_some_and(|(win, _, _)| win == id)
        {
            self.last_titlebar_click = None;
        }
        if let Some(press) = &self.titlebar_press {
            let matches = match press {
                TitlebarPress::Button { window, .. } | TitlebarPress::DragPending { window } => {
                    window == id
                }
            };
            if matches {
                self.titlebar_press = None;
            }
        }
        if let Some(action) = &self.pending_titlebar_action {
            let matches = match action {
                PendingTitlebarAction::PromoteDrag { window, .. }
                | PendingTitlebarAction::ButtonClick { window, .. } => window == id,
            };
            if matches {
                self.pending_titlebar_action = None;
            }
        }
        self.clear_agent_titlebar_state(id);
    }

    pub(super) fn window_titlebar_dynamic_state(
        &self,
        window: &Window,
        corner_radius: u32,
    ) -> Option<(
        i32,
        u32,
        u8,
        bool,
        Option<TitlebarButtonKind>,
        Option<TitlebarButtonKind>,
    )> {
        if window.titlebar_height <= 0 || !window.mapped {
            return None;
        }
        let content = window.content_geometry()?;
        let width_logical = window
            .layout_displayed_size()
            .map_or(f64::from(content.size.w), |size| size.w)
            .round()
            .max(1.0) as i32;
        let effective_radius = if window.mode() == WindowMode::Normal {
            corner_radius
        } else {
            0
        };
        let (focused, hovered_button, pressed_button) = if self.spaces.is_agent(window.space) {
            let runtime = self.agent_spaces.runtimes.get(&window.space);
            let focused = runtime
                .and_then(|runtime| runtime.focused_window.as_ref())
                == Some(&window.id);
            let hovered = runtime
                .and_then(|runtime| runtime.hovered_titlebar.as_ref())
                .filter(|(id, _)| *id == window.id)
                .and_then(|(_, part)| part.hovered_button());
            let pressed = runtime
                .and_then(|runtime| runtime.titlebar_press.as_ref())
                .and_then(|press| press.pressed_button_for(&window.id));
            (focused, hovered, pressed)
        } else {
            let focused = self.focused_window() == Some(&window.id);
            let hovered = self
                .hovered_titlebar
                .as_ref()
                .filter(|(id, _)| *id == window.id)
                .and_then(|(_, part)| part.hovered_button());
            let pressed = match &self.titlebar_press {
                Some(TitlebarPress::Button {
                    window: id,
                    kind,
                    inside: true,
                    ..
                }) if *id == window.id => Some(*kind),
                _ => None,
            };
            (focused, hovered, pressed)
        };
        let focus_step = (window.focus_weight(focused) * 32.0)
            .round()
            .clamp(0.0, 32.0) as u8;
        let maximized = window.mode() == WindowMode::Maximized;
        Some((
            width_logical,
            effective_radius,
            focus_step,
            maximized,
            hovered_button,
            pressed_button,
        ))
    }

    pub(super) fn window_titlebar_element<R: AppearanceRenderer>(
        &self,
        renderer: &mut R,
        window: &Window,
        params: TitlebarRenderParams,
    ) -> Result<Option<MemoryRenderBufferRenderElement<R>>, R::Error>
    where
        R::TextureId: Send + Clone + 'static,
    {
        let TitlebarRenderParams {
            location,
            resize,
            scale,
            opacity,
            corner_radius,
        } = params;
        let Some((
            width_logical,
            effective_radius,
            focus_step,
            maximized,
            hovered_button,
            pressed_button,
        )) = self.window_titlebar_dynamic_state(window, corner_radius)
        else {
            return Ok(None);
        };
        let logical_size: Size<i32, Logical> = (width_logical, window.titlebar_height).into();
        let render_scale: Scale<f64> = (scale.x * resize.x, scale.y * resize.y).into();
        let phys_w = (f64::from(logical_size.w) * render_scale.x)
            .round()
            .max(1.0) as i32;
        let phys_h = (f64::from(logical_size.h) * render_scale.y)
            .round()
            .max(1.0) as i32;
        let icon_id = window.icon().map(|icon| icon.id());

        let mut cache_slot = window.titlebar_cache.borrow_mut();
        let needs_rebuild = window.with_title_and_app_id(|title, app_id| {
            cache_slot.as_ref().is_none_or(|cache| {
                cache.key.width_logical != logical_size.w
                    || cache.key.height_logical != logical_size.h
                    || cache.key.phys_w != phys_w
                    || cache.key.phys_h != phys_h
                    || cache.key.corner_radius != effective_radius
                    || cache.key.focus_step != focus_step
                    || cache.key.maximized != maximized
                    || cache.key.hovered_button != hovered_button
                    || cache.key.pressed_button != pressed_button
                    || cache.key.style_revision != self.titlebar_style_revision
                    || cache.key.icon_id != icon_id
                    || cache.key.title.as_deref() != title
                    || cache.key.app_id.as_deref() != app_id
            })
        });
        if needs_rebuild {
            let (title, app_id) = window.with_title_and_app_id(|title, app_id| {
                (title.map(str::to_owned), app_id.map(str::to_owned))
            });
            let key = RenderKey {
                width_logical: logical_size.w,
                height_logical: logical_size.h,
                phys_w,
                phys_h,
                corner_radius: effective_radius,
                title: title.clone(),
                app_id,
                icon_id,
                focus_step,
                maximized,
                hovered_button,
                pressed_button,
                style_revision: self.titlebar_style_revision,
            };
            let icon_px = ((16.0 * render_scale.x.max(render_scale.y)).round() as u32).clamp(16, 64);
            let icon_data = if self.titlebar_style.show_icon {
                resolve_window_icon_argb(window, icon_px)
            } else {
                None
            };
            let pixels = rasterize_titlebar(
                &self.titlebar_style,
                logical_size,
                (phys_w, phys_h).into(),
                render_scale,
                effective_radius,
                title.as_deref(),
                icon_data
                    .as_ref()
                    .map(|(iw, ih, bytes)| (*iw, *ih, bytes.as_slice())),
                f32::from(focus_step) / 32.0,
                maximized,
                hovered_button,
                pressed_button,
            );
            let buffer = MemoryRenderBuffer::from_slice(
                &pixels,
                Fourcc::Argb8888,
                (phys_w, phys_h),
                1,
                Transform::Normal,
                None,
            );
            let (id, mut commit) = match cache_slot.take() {
                Some(prev) => (prev.id, prev.commit),
                None => (Id::new(), Default::default()),
            };
            commit.increment();
            *cache_slot = Some(TitlebarCache {
                id,
                commit,
                key,
                buffer,
                logical_size,
                phys_size: (phys_w, phys_h).into(),
            });
        }
        let cache = cache_slot.as_ref().unwrap();
        let scaled_logical: Size<i32, Logical> = (
            (f64::from(logical_size.w) * resize.x).round().max(1.0) as i32,
            (f64::from(logical_size.h) * resize.y).round().max(1.0) as i32,
        )
            .into();
        let element = MemoryRenderBufferRenderElement::from_buffer(
            renderer,
            location,
            &cache.buffer,
            Some(opacity),
            Some(Rectangle::from_size(
                (f64::from(cache.phys_size.w), f64::from(cache.phys_size.h)).into(),
            )),
            Some(scaled_logical),
            Kind::Unspecified,
        )?;
        let _ = cache.id;
        let _ = cache.commit;
        Ok(Some(element))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_supports_left_and_right_button_placement_custom_order_and_resize_band() {
        let mut style = TitlebarStyle::default();
        let rect = Rectangle::new((10.0, 20.0).into(), (500.0, 34.0).into());
        let right = compute_layout(rect, &style, false);
        assert_eq!(right.buttons.len(), 3);
        assert!(right.buttons[0].1.loc.x < right.buttons[1].1.loc.x);
        assert!(right.buttons[2].1.loc.x > 460.0);
        assert!(right.icon_rect.is_some());
        assert!(right.icon_rect.unwrap().loc.x < 30.0);

        // Top 4px resize edge hits TopLeft, Top, and TopRight when not maximized.
        assert_eq!(
            hit_test(rect, &style, false, (12.0, 21.0).into()),
            Some(TitlebarPart::Resize(xdg_toplevel::ResizeEdge::TopLeft))
        );
        assert_eq!(
            hit_test(rect, &style, false, (200.0, 21.0).into()),
            Some(TitlebarPart::Resize(xdg_toplevel::ResizeEdge::Top))
        );
        assert_eq!(
            hit_test(rect, &style, false, (505.0, 21.0).into()),
            Some(TitlebarPart::Resize(xdg_toplevel::ResizeEdge::TopRight))
        );

        // Maximized disables the top resize band so top-edge hits reach buttons and blank bar.
        let close_center = (
            right.buttons[2].1.loc.x + right.buttons[2].1.size.w * 0.5,
            22.0,
        );
        assert_eq!(
            hit_test(rect, &style, true, close_center.into()),
            Some(TitlebarPart::Button(TitlebarButtonKind::Close))
        );

        // Switching to left side with custom button order moves buttons to the left cluster.
        style.buttons_side = TitlebarButtonSide::Left;
        style.buttons = vec![TitlebarButtonKind::Close, TitlebarButtonKind::Minimize];
        let left = compute_layout(rect, &style, false);
        assert_eq!(left.buttons.len(), 2);
        assert_eq!(left.buttons[0].0, TitlebarButtonKind::Close);
        assert!(left.buttons[0].1.loc.x < 40.0);
        assert!(left.icon_rect.unwrap().loc.x > left.buttons[1].1.loc.x);
    }

    #[test]
    fn rasterizer_draws_symbols_traffic_lights_minimal_and_custom_icons() {
        for button_style in [
            TitlebarButtonStyle::Symbols,
            TitlebarButtonStyle::TrafficLights,
            TitlebarButtonStyle::Minimal,
        ] {
            let mut style = TitlebarStyle {
                button_style,
                ..Default::default()
            };
            style.icons.close = TitlebarIconSource::Glyph("X".into());
            let argb = rasterize_titlebar(
                &style,
                (320, 34).into(),
                (320, 34).into(),
                1.0.into(),
                12,
                Some("Afar Terminal"),
                None,
                1.0,
                false,
                Some(TitlebarButtonKind::Close),
                None,
            );
            assert_eq!(argb.len(), 320 * 34 * 4);
            // Corner pixel (0, 0) must be masked transparent when corner_radius = 12.
            let corner = u32::from_ne_bytes(argb[0..4].try_into().unwrap());
            assert_eq!(corner >> 24, 0);
            // Center pixel must be opaque/semi-opaque dark background.
            let center_idx = ((17 * 320 + 160) * 4) as usize;
            let center = u32::from_ne_bytes(argb[center_idx..center_idx + 4].try_into().unwrap());
            assert!((center >> 24) > 200);
        }
    }

    #[test]
    fn default_button_glyphs_render_crisp_at_1x_and_2x_without_restore_overlap() {
        let style = TitlebarStyle::default();
        for scale in [1.0, 2.0] {
            let logical = Size::from((320, 34));
            let phys = Size::from(((320.0 * scale) as i32, (34.0 * scale) as i32));
            let layout = compute_layout(Rectangle::from_size(logical.to_f64()), &style, true);
            let argb = rasterize_titlebar(
                &style,
                logical,
                phys,
                scale.into(),
                0,
                None,
                None,
                1.0,
                true,
                None,
                None,
            );
            let pw = phys.w;
            let bg_pixel = {
                let idx = ((17.0 * scale) as usize * pw as usize + 160 * scale as usize) * 4;
                u32::from_ne_bytes(argb[idx..idx + 4].try_into().unwrap())
            };
            // Each default button renders visible foreground pixels in its bounds.
            for (kind, rect) in &layout.buttons {
                let x0 = (rect.loc.x * scale).floor() as i32;
                let y0 = (rect.loc.y * scale).floor() as i32;
                let x1 = ((rect.loc.x + rect.size.w) * scale).ceil() as i32;
                let y1 = ((rect.loc.y + rect.size.h) * scale).ceil() as i32;
                let mut painted = 0usize;
                for y in y0..y1 {
                    for x in x0..x1 {
                        let idx = (y as usize * pw as usize + x as usize) * 4;
                        let px = u32::from_ne_bytes(argb[idx..idx + 4].try_into().unwrap());
                        if px != bg_pixel {
                            painted += 1;
                        }
                    }
                }
                assert!(painted > 0, "button {kind:?} rendered no glyph at scale {scale}");
            }
            // In maximized (Restore) mode, the center of the front square must remain untouched background.
            let max_rect = layout
                .buttons
                .iter()
                .find_map(|(k, r)| (*k == TitlebarButtonKind::Maximize).then_some(*r))
                .unwrap();
            let front_cx = ((max_rect.loc.x + max_rect.size.w * 0.5 - 1.1) * scale).round() as i32;
            let front_cy = ((max_rect.loc.y + max_rect.size.h * 0.5 + 1.1) * scale).round() as i32;
            let idx = (front_cy as usize * pw as usize + front_cx as usize) * 4;
            let px = u32::from_ne_bytes(argb[idx..idx + 4].try_into().unwrap());
            assert_eq!(
                px, bg_pixel,
                "restore rear outline overlapped interior of front square at scale {scale}"
            );
        }
    }

    #[test]
    fn rasterizer_interpolates_colors_smoothly_across_focus_weight() {
        let style = TitlebarStyle::default();
        let sample = |weight| {
            let argb = rasterize_titlebar(
                &style,
                (200, 34).into(),
                (200, 34).into(),
                1.0.into(),
                0,
                None,
                None,
                weight,
                false,
                None,
                None,
            );
            let idx = (17 * 200 + 100) * 4;
            let px = u32::from_ne_bytes(argb[idx..idx + 4].try_into().unwrap());
            ((px >> 16) & 0xff, (px >> 8) & 0xff, px & 0xff)
        };
        let unfocused = sample(0.0);
        let half = sample(0.5);
        let focused = sample(1.0);
        assert!(unfocused.0 < half.0 && half.0 < focused.0);
        assert!(unfocused.1 < half.1 && half.1 < focused.1);
        assert!(unfocused.2 < half.2 && half.2 < focused.2);
    }
}
