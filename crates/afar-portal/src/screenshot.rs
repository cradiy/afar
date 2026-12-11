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
}
