use smithay::{
    utils::Rectangle,
    wayland::{
        image_copy_capture::Frame,
        shm::{BufferCopyError, BufferData, copy_buffer_contents, copy_buffer_regions},
    },
};

use super::damage::{Rect, accumulate};

/// Copy the scene damage and the client's repair regions from an upright image.
pub(super) fn copy_damage(
    frame: &Frame,
    pixels: &[u8],
    layout: BufferData,
    scene: &[Rect],
) -> Result<(), BufferCopyError> {
    let buffer = frame.buffer();
    let bounds = Rectangle::from_size((layout.width, layout.height).into());
    if scene == [bounds] {
        return copy_buffer_contents(&buffer, pixels, layout);
    }

    let client = frame.damage();
    let mut combined = Vec::new();
    let regions = if client.is_empty() {
        scene
    } else {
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
        &combined
    };
    if regions.contains(&bounds) {
        return copy_buffer_contents(&buffer, pixels, layout);
    }

    let regions: Vec<_> = regions
        .iter()
        .map(|rect| {
            Rectangle::new(
                (rect.loc.x, rect.loc.y).into(),
                (rect.size.w, rect.size.h).into(),
            )
        })
        .collect();
    copy_buffer_regions(&buffer, pixels, layout, &regions)
}
