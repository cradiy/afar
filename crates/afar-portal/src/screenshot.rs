use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::{
        fd::{AsFd, BorrowedFd},
        unix::{fs::{DirBuilderExt, OpenOptionsExt}, net::UnixStream},
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use futures_lite::future;
use rustix::event::{PollFd, PollFlags, Timespec, poll};

use crate::{
    Result, SourceTarget,
    capture::{Capture, CapturedFrame},
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Capture a single ARGB8888 frame for `target` over `ext_image_copy_capture_v1`.
/// Returns `Ok(None)` if cancelled before a frame arrives.
pub(crate) async fn capture_one_frame(
    path: PathBuf,
    target: SourceTarget,
    cursor: bool,
    cancelled: async_channel::Receiver<()>,
) -> Result<Option<CapturedFrame>> {
    let (stop, control) = UnixStream::pair()?;
    let (send, receive) = async_channel::bounded(1);
    thread::Builder::new()
        .name("afar-screenshot".into())
        .spawn(move || {
            let result = capture_one_frame_blocking(&path, &target, cursor, control.as_fd())
                .map_err(|error| error.to_string());
            let _ = send.send_blocking(result);
        })?;
    let outcome = future::or(
        async { Some(receive.recv().await) },
        async {
            let _ = cancelled.recv().await;
            None
        },
    )
    .await;
    drop(stop);
    match outcome {
        None => Ok(None),
        Some(Ok(Ok(frame))) => Ok(frame),
        Some(Ok(Err(error))) => Err(error.into()),
        Some(Err(error)) => Err(error.into()),
    }
}

pub(crate) fn capture_one_frame_blocking(
    path: &Path,
    target: &SourceTarget,
    cursor: bool,
    stop: BorrowedFd<'_>,
) -> Result<Option<CapturedFrame>> {
    if is_stopped(stop) {
        return Ok(None);
    }
    let mut capture = match Capture::connect(path, stop) {
        Ok(capture) => capture,
        Err(_) if is_stopped(stop) => return Ok(None),
        Err(error) => return Err(error),
    };
    match capture.select(target, cursor, stop) {
        Ok(()) => {}
        Err(_) if is_stopped(stop) => return Ok(None),
        Err(error) => return Err(error),
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if is_stopped(stop) {
            return Ok(None);
        }
        capture.dispatch_pending()?;
        if let Some(frame) = capture.take_frame()? {
            return Ok(Some(frame));
        }
        if !capture.in_flight() {
            capture.request()?;
        }
        capture.flush()?;
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or("Screenshot capture timed out")?;
        let wayland = capture.fd();
        let mut fds = [
            PollFd::new(&stop, PollFlags::IN),
            PollFd::new(&wayland, PollFlags::IN),
        ];
        if poll(&mut fds, Some(&Timespec::try_from(remaining)?))? == 0 {
            return Err("Screenshot capture timed out".into());
        }
        if !fds[0].revents().is_empty() {
            return Ok(None);
        }
        if !fds[1].revents().is_empty() {
            capture.read()?;
        }
    }
}

fn is_stopped(stop: BorrowedFd<'_>) -> bool {
    let mut fds = [PollFd::new(&stop, PollFlags::IN)];
    matches!(poll(&mut fds, Some(&Timespec::default())), Ok(n) if n > 0 && !fds[0].revents().is_empty())
}

/// Convert native-endian ARGB8888 pixels into an RGBA8 PNG byte stream.
pub fn encode_argb8888_png(size: (u32, u32), pixels: &[u8]) -> Result<Vec<u8>> {
    let expected = usize::try_from(size.0)
        .ok()
        .and_then(|w| usize::try_from(size.1).ok()?.checked_mul(w)?.checked_mul(4))
        .ok_or("Screenshot dimensions overflow")?;
    if size.0 == 0 || size.1 == 0 || pixels.len() != expected {
        return Err("Screenshot buffer dimensions do not match pixel length".into());
    }
    let mut rgba = Vec::with_capacity(expected);
    for chunk in pixels.chunks_exact(4) {
        let px = u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        rgba.push(((px >> 16) & 0xff) as u8);
        rgba.push(((px >> 8) & 0xff) as u8);
        rgba.push((px & 0xff) as u8);
        rgba.push(((px >> 24) & 0xff) as u8);
    }
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, size.0, size.1);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&rgba)?;
    writer.finish()?;
    Ok(out)
}

/// Crop rectangle in physical buffer pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Convert two logical surface drag endpoints into a clamped physical pixel
/// crop rectangle. Returns `None` when the drag covers zero area.
pub fn logical_drag_to_pixel_rect(
    buffer_size: (u32, u32),
    logical_size: (u32, u32),
    start: (f64, f64),
    end: (f64, f64),
) -> Option<PixelRect> {
    let (bw, bh) = buffer_size;
    if bw == 0 || bh == 0 {
        return None;
    }
    let lw = if logical_size.0 > 0 {
        f64::from(logical_size.0)
    } else {
        f64::from(bw)
    };
    let lh = if logical_size.1 > 0 {
        f64::from(logical_size.1)
    } else {
        f64::from(bh)
    };
    let to_px_x = |v: f64| ((v / lw) * f64::from(bw)).round().clamp(0.0, f64::from(bw)) as u32;
    let to_px_y = |v: f64| ((v / lh) * f64::from(bh)).round().clamp(0.0, f64::from(bh)) as u32;
    let x0 = to_px_x(start.0.min(end.0));
    let x1 = to_px_x(start.0.max(end.0));
    let y0 = to_px_y(start.1.min(end.1));
    let y1 = to_px_y(start.1.max(end.1));
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    Some(PixelRect {
        x: x0,
        y: y0,
        width: x1 - x0,
        height: y1 - y0,
    })
}

/// Crop a rectangular sub-image out of a native-endian ARGB8888 buffer.
pub fn crop_argb8888(
    buffer_size: (u32, u32),
    pixels: &[u8],
    rect: PixelRect,
) -> Result<((u32, u32), Vec<u8>)> {
    let (bw, bh) = buffer_size;
    let expected = usize::try_from(bw)
        .ok()
        .and_then(|w| usize::try_from(bh).ok()?.checked_mul(w)?.checked_mul(4))
        .ok_or("Screenshot buffer dimensions overflow")?;
    if bw == 0 || bh == 0 || pixels.len() != expected {
        return Err("Screenshot buffer dimensions do not match pixel length".into());
    }
    if rect.width == 0
        || rect.height == 0
        || rect.x.checked_add(rect.width).is_none_or(|end| end > bw)
        || rect.y.checked_add(rect.height).is_none_or(|end| end > bh)
    {
        return Err("Screenshot crop rectangle is out of bounds".into());
    }
    let src_stride = bw as usize * 4;
    let dst_stride = rect.width as usize * 4;
    let mut out = Vec::with_capacity(dst_stride * rect.height as usize);
    for row in rect.y..(rect.y + rect.height) {
        let start = row as usize * src_stride + rect.x as usize * 4;
        out.extend_from_slice(&pixels[start..start + dst_stride]);
    }
    Ok(((rect.width, rect.height), out))
}

/// Render an interactive area-selection preview buffer from a frozen ARGB8888
/// capture: pixels outside `selection` are dimmed 50%, pixels inside remain at
/// full brightness, and the selection's 1px perimeter is drawn solid white.
pub fn render_area_selection_overlay(
    buffer_size: (u32, u32),
    source_pixels: &[u8],
    selection: Option<PixelRect>,
) -> Vec<u8> {
    let (bw, bh) = buffer_size;
    let mut out = vec![0_u8; source_pixels.len()];
    let expected = bw as usize * bh as usize * 4;
    if bw == 0 || bh == 0 || source_pixels.len() != expected {
        return out;
    }
    let sel_x1 = selection.map(|r| r.x.saturating_add(r.width));
    let sel_y1 = selection.map(|r| r.y.saturating_add(r.height));
    for y in 0..bh {
        let row_offset = y as usize * bw as usize * 4;
        for x in 0..bw {
            let offset = row_offset + x as usize * 4;
            let px = u32::from_ne_bytes([
                source_pixels[offset],
                source_pixels[offset + 1],
                source_pixels[offset + 2],
                source_pixels[offset + 3],
            ]);
            let rendered = match (selection, sel_x1, sel_y1) {
                (Some(r), Some(x1), Some(y1)) if x >= r.x && x < x1 && y >= r.y && y < y1 => {
                    if x == r.x || x + 1 == x1 || y == r.y || y + 1 == y1 {
                        0xffff_ffff
                    } else {
                        px
                    }
                }
                _ => (px & 0xff00_0000) | ((px >> 1) & 0x007f_7f7f),
            };
            out[offset..offset + 4].copy_from_slice(&rendered.to_ne_bytes());
        }
    }
    out
}

/// Sample one normalized sRGB pixel `(r, g, b)` in `0.0..=1.0` from a captured
/// native-endian ARGB8888 buffer using logical surface coordinates.
pub fn sample_argb8888_pixel(
    buffer_size: (u32, u32),
    pixels: &[u8],
    x: f64,
    y: f64,
    logical_size: (u32, u32),
) -> Option<(f64, f64, f64)> {
    let (bw, bh) = buffer_size;
    if bw == 0 || bh == 0 {
        return None;
    }
    let expected = usize::try_from(bw)
        .ok()?
        .checked_mul(usize::try_from(bh).ok()?)?
        .checked_mul(4)?;
    if pixels.len() != expected {
        return None;
    }
    let lw = if logical_size.0 > 0 {
        f64::from(logical_size.0)
    } else {
        f64::from(bw)
    };
    let lh = if logical_size.1 > 0 {
        f64::from(logical_size.1)
    } else {
        f64::from(bh)
    };
    let px = ((x / lw) * f64::from(bw))
        .floor()
        .clamp(0.0, f64::from(bw - 1)) as usize;
    let py = ((y / lh) * f64::from(bh))
        .floor()
        .clamp(0.0, f64::from(bh - 1)) as usize;
    let offset = (py * bw as usize + px) * 4;
    let chunk = &pixels[offset..offset + 4];
    let pixel = u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
    let r = f64::from((pixel >> 16) & 0xff) / 255.0;
    let g = f64::from((pixel >> 8) & 0xff) / 255.0;
    let b = f64::from(pixel & 0xff) / 255.0;
    Some((r, g, b))
}

fn screenshot_dir() -> Result<PathBuf> {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .map(|dir| dir.join("afar-portal").join("screenshots"))
        .unwrap_or_else(|| std::env::temp_dir().join("afar-portal-screenshots"));
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true).mode(0o700);
    builder.create(&base)?;
    Ok(base)
}

/// Encode `pixels` as PNG, write to a private user-owned file, and return its
/// path and `file://` URI.
pub(crate) fn write_screenshot_png(size: (u32, u32), pixels: &[u8]) -> Result<(PathBuf, String)> {
    let bytes = encode_argb8888_png(size, pixels)?;
    let dir = screenshot_dir()?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = dir.join(format!(
        "screenshot-{}-{}-{}-{seq}.png",
        now.as_secs(),
        now.subsec_nanos(),
        std::process::id(),
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    file.write_all(&bytes)?;
    file.flush()?;
    let uri = path_to_file_uri(&path);
    Ok((path, uri))
}

pub fn path_to_file_uri(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut uri = String::from("file://");
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~') {
            uri.push(byte as char);
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_png_and_sample_pixel_decode_argb8888_correctly() {
        // 2x1 image: left = opaque red (#ff1020), right = opaque blue (#0840f0)
        let left = 0xff_ff_10_20_u32.to_ne_bytes();
        let right = 0xff_08_40_f0_u32.to_ne_bytes();
        let mut pixels = Vec::new();
        pixels.extend_from_slice(&left);
        pixels.extend_from_slice(&right);

        let encoded = encode_argb8888_png((2, 1), &pixels).unwrap();
        let decoder = png::Decoder::new(std::io::Cursor::new(&encoded));
        let mut reader = decoder.read_info().unwrap();
        let mut decoded = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut decoded).unwrap();
        assert_eq!((info.width, info.height), (2, 1));
        assert_eq!(&decoded[..8], &[0xff, 0x10, 0x20, 0xff, 0x08, 0x40, 0xf0, 0xff]);

        // HiDPI logical 1x1 mapped onto 2x1 buffer: x=0.25 -> left, x=0.75 -> right.
        let (r0, g0, b0) = sample_argb8888_pixel((2, 1), &pixels, 0.25, 0.5, (1, 1)).unwrap();
        assert!((r0 - 1.0).abs() < 1e-9);
        assert!((g0 - 0x10 as f64 / 255.0).abs() < 1e-9);
        assert!((b0 - 0x20 as f64 / 255.0).abs() < 1e-9);

        let (r1, g1, b1) = sample_argb8888_pixel((2, 1), &pixels, 0.75, 0.5, (1, 1)).unwrap();
        assert!((r1 - 0x08 as f64 / 255.0).abs() < 1e-9);
        assert!((g1 - 0x40 as f64 / 255.0).abs() < 1e-9);
        assert!((b1 - 0xf0 as f64 / 255.0).abs() < 1e-9);
    }

    #[test]
    fn file_uri_percent_encodes_spaces_and_special_bytes() {
        assert_eq!(
            path_to_file_uri(Path::new("/tmp/my shot #1.png")),
            "file:///tmp/my%20shot%20%231.png"
        );
    }

    #[test]
    fn drag_to_rect_crop_and_selection_overlay_handle_hidpi_reverse_drag_and_border() {
        // 4x4 image where pixel (x, y) encodes unique RGB (x*40, y*40, 0x80).
        let mut pixels = Vec::with_capacity(4 * 4 * 4);
        for y in 0..4_u32 {
            for x in 0..4_u32 {
                let px = 0xff00_0000 | ((x * 40) << 16) | ((y * 40) << 8) | 0x80;
                pixels.extend_from_slice(&px.to_ne_bytes());
            }
        }
        // HiDPI 2x2 logical space -> reverse drag from (1.5, 1.5) to (0.5, 0.5) => pixel rect (1, 1, 2, 2).
        let rect = logical_drag_to_pixel_rect((4, 4), (2, 2), (1.5, 1.5), (0.5, 0.5)).unwrap();
        assert_eq!(
            rect,
            PixelRect {
                x: 1,
                y: 1,
                width: 2,
                height: 2
            }
        );
        // Zero-area click returns None.
        assert_eq!(
            logical_drag_to_pixel_rect((4, 4), (2, 2), (1.0, 1.0), (1.0, 1.0)),
            None
        );

        let (size, cropped) = crop_argb8888((4, 4), &pixels, rect).unwrap();
        assert_eq!(size, (2, 2));
        let top_left = u32::from_ne_bytes(cropped[0..4].try_into().unwrap());
        let bottom_right = u32::from_ne_bytes(cropped[12..16].try_into().unwrap());
        assert_eq!(top_left, 0xff00_0000 | (40 << 16) | (40 << 8) | 0x80);
        assert_eq!(bottom_right, 0xff00_0000 | (80 << 16) | (80 << 8) | 0x80);

        // Selection overlay dims outside (0,0) and draws white perimeter on (1,1).
        let overlay = render_area_selection_overlay(
            (4, 4),
            &pixels,
            Some(PixelRect {
                x: 1,
                y: 1,
                width: 3,
                height: 3,
            }),
        );
        let outside = u32::from_ne_bytes(overlay[0..4].try_into().unwrap());
        assert_eq!(outside, 0xff00_0040);
        let border = u32::from_ne_bytes(overlay[(4 + 1) * 4..(4 + 2) * 4].try_into().unwrap());
        assert_eq!(border, 0xffff_ffff);
        let inside = u32::from_ne_bytes(overlay[(2 * 4 + 2) * 4..(2 * 4 + 3) * 4].try_into().unwrap());
        assert_eq!(inside, 0xff00_0000 | (80 << 16) | (80 << 8) | 0x80);
    }
}
