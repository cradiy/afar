use std::{io, rc::Rc, sync::Arc};

use smithay::{
    backend::{
        allocator::Fourcc,
        drm::{DrmDeviceFd, PlaneConfig, PlaneState},
    },
    reexports::drm::control::{Device as _, dumbbuffer::DumbBuffer, framebuffer, plane},
    utils::{Buffer as BufferCoord, Physical, Point, Rectangle, Size, Transform},
};

/// Premultiplied ARGB8888 cursor image and physical placement for DRM cursor planes.
#[derive(Debug, Clone)]
pub struct HardwareCursorBitmap {
    /// Stable cache key for pixel content (unchanged when only position moves).
    pub key: u64,
    pub width: u32,
    pub height: u32,
    /// Premultiplied ARGB8888 bytes (`width * height * 4`, native-endian u32 = `[B, G, R, A]` on LE).
    pub argb: Arc<[u8]>,
    /// Physical top-left placement on the CRTC in output-local physical pixels.
    pub location: Point<i32, Physical>,
    /// Scale factor from source pixels to CRTC physical pixels (`1.0` when already physical-sized).
    pub scale: f64,
}

#[derive(Debug)]
pub(super) struct CursorFramebuffer {
    device: DrmDeviceFd,
    buffer: DumbBuffer,
    pub(super) framebuffer: framebuffer::Handle,
    pub(super) size: Size<u32, BufferCoord>,
}

impl CursorFramebuffer {
    pub(super) fn from_pixels(
        device: &DrmDeviceFd,
        size: Size<u32, BufferCoord>,
        pixels: &[u8],
    ) -> io::Result<Self> {
        let mut buffer = device.create_dumb_buffer((size.w, size.h), Fourcc::Argb8888, 32)?;
        let result = (|| {
            let mut mapping = device.map_dumb_buffer(&mut buffer)?;
            let row_bytes = (size.w as usize) * 4;
            let pitch = mapping.len() / (size.h as usize).max(1);
            if pitch == row_bytes && mapping.len() >= pixels.len() {
                mapping[..pixels.len()].copy_from_slice(pixels);
            } else {
                for y in 0..size.h as usize {
                    let src_start = y * row_bytes;
                    let dst_start = y * pitch;
                    mapping[dst_start..dst_start + row_bytes]
                        .copy_from_slice(&pixels[src_start..src_start + row_bytes]);
                }
            }
            drop(mapping);
            device.add_framebuffer(&buffer, 32, 32)
        })();
        match result {
            Ok(framebuffer) => Ok(Self {
                device: device.clone(),
                buffer,
                framebuffer,
                size,
            }),
            Err(error) => {
                let _ = device.destroy_dumb_buffer(buffer);
                Err(error)
            }
        }
    }
}

impl Drop for CursorFramebuffer {
    fn drop(&mut self) {
        let _ = self.device.destroy_framebuffer(self.framebuffer);
        let _ = self.device.destroy_dumb_buffer(self.buffer);
    }
}

#[derive(Debug)]
pub(super) struct CursorUpload {
    pub(super) fb: Rc<CursorFramebuffer>,
    pub(super) key: u64,
    pub(super) scale_bits: u64,
}

#[derive(Debug, Clone)]
pub(crate) struct CursorPlaneSlot {
    pub(super) fb: Rc<CursorFramebuffer>,
    pub(super) position: Point<i32, Physical>,
}

impl CursorPlaneSlot {
    pub(super) fn same_state(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.fb, &other.fb) && self.position == other.position
    }
}

#[derive(Debug)]
pub(crate) struct PreparedCursor {
    pub(crate) slot: Option<CursorPlaneSlot>,
    pub(crate) changed: bool,
}

pub(super) fn cursor_plane_state(
    handle: plane::Handle,
    slot: Option<&CursorPlaneSlot>,
) -> PlaneState<'static> {
    PlaneState {
        handle,
        config: slot.map(|slot| {
            let size = slot.fb.size;
            PlaneConfig {
                src: Rectangle::from_size((f64::from(size.w), f64::from(size.h)).into()),
                dst: Rectangle::new(slot.position, (size.w as i32, size.h as i32).into()),
                transform: Transform::Normal,
                alpha: 1.0,
                damage_clips: None,
                fb: slot.fb.framebuffer,
                fence: None,
            }
        }),
    }
}

/// Rasterizes premultiplied ARGB8888 cursor pixels into a transparent `dst_w x dst_h`
/// cursor-plane image at `(0, 0)`, applying bilinear scaling when `scale != 1.0`.
/// Returns `None` if the scaled image does not fit within `dst_w x dst_h` or input is invalid.
pub(super) fn rasterize_cursor_argb(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    scale: f64,
    dst_w: u32,
    dst_h: u32,
) -> Option<Vec<u8>> {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 || !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let expected_len = (src_w as usize).checked_mul(src_h as usize)?.checked_mul(4)?;
    if src.len() != expected_len {
        return None;
    }
    let scaled_w = (f64::from(src_w) * scale).round();
    let scaled_h = (f64::from(src_h) * scale).round();
    if scaled_w < 1.0 || scaled_h < 1.0 {
        return None;
    }
    let scaled_w = scaled_w as u32;
    let scaled_h = scaled_h as u32;
    if scaled_w > dst_w || scaled_h > dst_h {
        return None;
    }
    let dst_len = (dst_w as usize).checked_mul(dst_h as usize)?.checked_mul(4)?;
    let mut dst = vec![0u8; dst_len];

    if scaled_w == src_w && scaled_h == src_h {
        let src_row = (src_w as usize) * 4;
        let dst_row = (dst_w as usize) * 4;
        for y in 0..src_h as usize {
            dst[y * dst_row..y * dst_row + src_row]
                .copy_from_slice(&src[y * src_row..y * src_row + src_row]);
        }
        return Some(dst);
    }

    let max_x = (src_w - 1) as f64;
    let max_y = (src_h - 1) as f64;
    for dy in 0..scaled_h {
        let sy = (((f64::from(dy) + 0.5) / scale) - 0.5).clamp(0.0, max_y);
        let y0 = sy.floor() as u32;
        let y1 = (y0 + 1).min(src_h - 1);
        let fy = sy - f64::from(y0);
        for dx in 0..scaled_w {
            let sx = (((f64::from(dx) + 0.5) / scale) - 0.5).clamp(0.0, max_x);
            let x0 = sx.floor() as u32;
            let x1 = (x0 + 1).min(src_w - 1);
            let fx = sx - f64::from(x0);

            let p00 = ((y0 * src_w + x0) * 4) as usize;
            let p10 = ((y0 * src_w + x1) * 4) as usize;
            let p01 = ((y1 * src_w + x0) * 4) as usize;
            let p11 = ((y1 * src_w + x1) * 4) as usize;

            let w00 = (1.0 - fx) * (1.0 - fy);
            let w10 = fx * (1.0 - fy);
            let w01 = (1.0 - fx) * fy;
            let w11 = fx * fy;

            let out = ((dy * dst_w + dx) * 4) as usize;
            for c in 0..4 {
                let value = f64::from(src[p00 + c]) * w00
                    + f64::from(src[p10 + c]) * w10
                    + f64::from(src[p01 + c]) * w01
                    + f64::from(src[p11 + c]) * w11;
                dst[out + c] = value.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    Some(dst)
}

#[cfg(test)]
mod tests {
    use super::rasterize_cursor_argb;

    #[test]
    fn rasterize_pads_native_cursor_into_plane_and_rejects_oversized() {
        let src = [
            10, 20, 30, 255, 40, 50, 60, 255, // row 0
            70, 80, 90, 255, 100, 110, 120, 255, // row 1
        ];
        let padded = rasterize_cursor_argb(&src, 2, 2, 1.0, 4, 4).unwrap();
        assert_eq!(padded.len(), 4 * 4 * 4);
        assert_eq!(&padded[0..8], &src[0..8]);
        assert_eq!(&padded[8..16], &[0; 8]);
        assert_eq!(&padded[16..24], &src[8..16]);
        assert_eq!(&padded[32..], &[0; 32]);

        // Oversized cursor at 1x or after HiDPI scaling falls back (`None`).
        assert!(rasterize_cursor_argb(&src, 2, 2, 1.0, 1, 4).is_none());
        assert!(rasterize_cursor_argb(&src, 2, 2, 2.5, 4, 4).is_none());
        assert!(rasterize_cursor_argb(&src, 2, 2, 0.0, 4, 4).is_none());
        assert!(rasterize_cursor_argb(&src, 2, 2, f64::NAN, 4, 4).is_none());
    }

    #[test]
    fn rasterize_scales_premultiplied_argb_cleanly_for_hidpi_outputs() {
        // 2x1: opaque red on left (LE ARGB = [0, 0, 255, 255]), transparent right.
        let src = [0, 0, 255, 255, 0, 0, 0, 0];
        let scaled = rasterize_cursor_argb(&src, 2, 1, 2.0, 4, 4).unwrap();
        // Scaled width = 4, height = 2; leftmost pixel stays pure red, rightmost stays transparent.
        assert_eq!(&scaled[0..4], &[0, 0, 255, 255]);
        assert_eq!(&scaled[12..16], &[0, 0, 0, 0]);
        // Center transition samples blend smoothly between red and transparent.
        assert!(scaled[6] > 0 && scaled[6] < 255);
        assert_eq!(scaled[6], scaled[7]);
        // Rows below scaled_h=2 remain zero-padded transparent.
        assert!(scaled[2 * 4 * 4..].iter().all(|&b| b == 0));
    }
}
