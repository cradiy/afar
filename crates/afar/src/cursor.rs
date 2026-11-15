use std::{
    collections::HashMap,
    io,
    time::{Duration, Instant},
};

use afar_core::wayland::{CursorImage, WaylandServer};
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{
                Kind,
                memory::{MemoryBuffer, MemoryRenderBuffer, MemoryRenderBufferRenderElement},
            },
            gles::GlesRenderer,
        },
    },
    input::pointer::CursorIcon,
    utils::{Logical, Point, Transform},
};

use crate::Result;

struct Frame {
    memory: MemoryBuffer,
    buffer: MemoryRenderBuffer,
    hotspot: (f64, f64),
    delay: Duration,
}

pub(super) struct NativeCursor {
    shapes: HashMap<CursorIcon, Vec<Frame>>,
    current: Option<(CursorIcon, Instant)>,
}

impl NativeCursor {
    pub fn load() -> Result<Self> {
        use CursorIcon::*;
        let theme = xcursor::CursorTheme::load(
            &std::env::var("XCURSOR_THEME").unwrap_or_else(|_| "default".into()),
        );
        let size = match std::env::var("XCURSOR_SIZE") {
            Ok(value) => value.parse::<u32>()?,
            Err(std::env::VarError::NotPresent) => 24,
            Err(error) => return Err(error.into()),
        };
        if size == 0 {
            return Err(io::Error::other("XCURSOR_SIZE must be positive").into());
        }
        let icons = [
            Default,
            ContextMenu,
            Help,
            Pointer,
            Progress,
            Wait,
            Cell,
            Crosshair,
            Text,
            VerticalText,
            Alias,
            Copy,
            Move,
            NoDrop,
            NotAllowed,
            Grab,
            Grabbing,
            EResize,
            NResize,
            NeResize,
            NwResize,
            SResize,
            SeResize,
            SwResize,
            WResize,
            EwResize,
            NsResize,
            NeswResize,
            NwseResize,
            ColResize,
            RowResize,
            AllScroll,
            ZoomIn,
            ZoomOut,
            DndAsk,
            AllResize,
        ];
        let mut shapes = HashMap::new();
        for icon in icons {
            let path = theme
                .load_icon(icon.name())
                .ok_or_else(|| io::Error::other(format!("cursor theme has no {}", icon.name())))?;
            let images = xcursor::parser::parse_xcursor(&std::fs::read(&path)?)
                .ok_or_else(|| io::Error::other(format!("invalid cursor {}", path.display())))?;
            let nominal = images
                .iter()
                .min_by_key(|image| image.size.abs_diff(size))
                .ok_or_else(|| io::Error::other("cursor has no images"))?
                .size;
            let selected: Vec<_> = images
                .into_iter()
                .filter(|image| image.size == nominal)
                .collect();
            let animated = selected.len() > 1;
            let mut frames = Vec::with_capacity(selected.len());
            for image in selected {
                let width = i32::try_from(image.width)?;
                let height = i32::try_from(image.height)?;
                if width == 0
                    || height == 0
                    || image.xhot >= image.width
                    || image.yhot >= image.height
                    || (animated && image.delay == 0)
                {
                    return Err(io::Error::other(format!(
                        "invalid cursor frame {}",
                        path.display()
                    ))
                    .into());
                }
                let memory =
                    MemoryBuffer::from_slice(&image.pixels_rgba, Fourcc::Argb8888, (width, height));
                frames.push(Frame {
                    buffer: MemoryRenderBuffer::from_memory(
                        memory.clone(),
                        1,
                        Transform::Normal,
                        None,
                    ),
                    memory,
                    hotspot: (image.xhot as f64, image.yhot as f64),
                    delay: Duration::from_millis(image.delay.into()),
                });
            }
            shapes.insert(icon, frames);
        }
        Ok(Self {
            shapes,
            current: None,
        })
    }

    pub fn clear_render_cache(&mut self) {
        for frame in self.shapes.values_mut().flatten() {
            frame.buffer =
                MemoryRenderBuffer::from_memory(frame.memory.clone(), 1, Transform::Normal, None);
        }
    }

    pub fn prepare(
        &mut self,
        server: &WaylandServer,
        renderer: &mut GlesRenderer,
    ) -> Result<(
        Option<MemoryRenderBufferRenderElement<GlesRenderer>>,
        Option<Duration>,
    )> {
        let (CursorImage::Named(icon), Some(position)) =
            (server.cursor_image(), server.cursor_position())
        else {
            self.current = None;
            return Ok((None, None));
        };
        let now = Instant::now();
        if !self.current.is_some_and(|(current, _)| current == *icon) {
            self.current = Some((*icon, now));
        }
        let frames = &self.shapes[icon];
        let (index, next) = if frames.len() == 1 {
            (0, None)
        } else {
            let cycle: Duration = frames.iter().map(|frame| frame.delay).sum();
            let mut elapsed = (now - self.current.unwrap().1).as_nanos() % cycle.as_nanos();
            let index = frames
                .iter()
                .position(|frame| {
                    if elapsed < frame.delay.as_nanos() {
                        true
                    } else {
                        elapsed -= frame.delay.as_nanos();
                        false
                    }
                })
                .unwrap();
            (
                index,
                Some(frames[index].delay - Duration::from_nanos(elapsed as u64)),
            )
        };
        let frame = &frames[index];
        let configuration = server
            .output_configuration()
            .expect("visible cursor belongs to a configured output");
        let scale = configuration.scale;
        let location = Point::<f64, Logical>::from((
            position.x - frame.hotspot.0 - f64::from(configuration.location.x),
            position.y - frame.hotspot.1 - f64::from(configuration.location.y),
        ))
        .to_physical(scale);
        Ok((
            Some(MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                location,
                &frame.buffer,
                None,
                None,
                None,
                Kind::Cursor,
            )?),
            next,
        ))
    }
}
