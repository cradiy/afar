use smithay::{
    reexports::wayland_server::protocol::{wl_buffer::WlBuffer, wl_shm},
    utils::Rectangle,
    wayland::{
        image_copy_capture::Frame,
        shm::{BufferCopyError, BufferData, copy_buffer_contents, copy_buffer_regions},
    },
};

use super::damage::{Rect, accumulate};

/// Add the client's repair regions when the scene damage alone is insufficient.
pub(super) fn with_client_damage(frame: &Frame, scene: &[Rect], bounds: Rect) -> Option<Vec<Rect>> {
    if scene == [bounds] {
        return None;
    }
    let client = frame.damage();
    if client.is_empty() {
        return None;
    }
    let mut combined = Vec::new();
    accumulate(
        scene
            .iter()
            .copied()
            .chain(client.into_iter().filter_map(|rect| {
                Rect::new(
                    (rect.loc.x, rect.loc.y).into(),
                    (rect.size.w, rect.size.h).into(),
                )
                .intersection(bounds)
            })),
        &mut combined,
    );
    Some(combined)
}

/// Packed, upright ARGB pixels for a rectangle of the capture scene.
pub(crate) struct ShmReadback<'a> {
    pub bounds: Rect,
    pub pixels: &'a [u8],
}

impl ShmReadback<'_> {
    fn layout(&self, region: Rect) -> BufferData {
        debug_assert!(self.bounds.contains_rect(region));
        let offset = region.loc - self.bounds.loc;
        let stride = self.bounds.size.w * 4;
        BufferData {
            offset: offset.y * stride + offset.x * 4,
            width: region.size.w,
            height: region.size.h,
            stride,
            format: wl_shm::Format::Argb8888,
        }
    }

    pub(in crate::wayland) fn copy_region(
        &self,
        buffer: &WlBuffer,
        region: Rect,
    ) -> Result<(), BufferCopyError> {
        copy_buffer_contents(buffer, self.pixels, self.layout(region))
    }

    pub(super) fn copy_image(
        self,
        frame: &Frame,
        damage: Option<&[Rect]>,
    ) -> Result<(), BufferCopyError> {
        let buffer = frame.buffer();
        let Some(regions) = damage
            .filter(|regions| self.bounds.loc != (0, 0).into() || !regions.contains(&self.bounds))
        else {
            return self.copy_region(&buffer, self.bounds);
        };
        let regions: Vec<_> = regions
            .iter()
            .map(|rect| {
                let loc = rect.loc - self.bounds.loc;
                Rectangle::new((loc.x, loc.y).into(), (rect.size.w, rect.size.h).into())
            })
            .collect();
        copy_buffer_regions(
            &buffer,
            self.pixels,
            self.layout(self.bounds),
            (self.bounds.loc.x, self.bounds.loc.y).into(),
            &regions,
        )
    }
}
