use std::{
    collections::HashMap,
    io,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use afar_core::{
    backend::{CursorElements, HardwareCursorBitmap},
    wayland::{CursorImage, WaylandServer},
};
use smithay::{
    backend::{
        allocator::Fourcc,
        input::TabletToolDescriptor,
        renderer::{
            element::{
                Element, Kind,
                memory::{MemoryBuffer, MemoryRenderBuffer, MemoryRenderBufferRenderElement},
            },
            gles::GlesRenderer,
        },
    },
    input::pointer::CursorIcon,
    utils::{Logical, Point, Rectangle, Transform},
};

use crate::Result;

#[cfg(test)]
#[path = "cursor/tests.rs"]
mod tests;

static NEXT_CURSOR_KEY: AtomicU64 = AtomicU64::new(1);

struct Frame {
    key: u64,
    width: u32,
    height: u32,
    argb: Arc<[u8]>,
    memory: MemoryBuffer,
    buffer: MemoryRenderBuffer,
    hotspot: (f64, f64),
    delay: Duration,
}

pub(super) struct NativeCursor {
    shapes: HashMap<CursorIcon, Vec<Frame>>,
    current: Option<(CursorIcon, Instant)>,
    tablets: HashMap<TabletToolDescriptor, Option<(CursorIcon, Instant)>>,
}

impl NativeCursor {
    pub fn load(theme: Option<&str>, size: Option<u32>) -> Result<Self> {
        use CursorIcon::*;
        let resolved_theme = theme
            .map(ToOwned::to_owned)
            .or_else(|| std::env::var("XCURSOR_THEME").ok())
            .unwrap_or_else(|| "default".into());
        let theme = xcursor::CursorTheme::load(&resolved_theme);
        let size = match size {
            Some(value) => value,
            None => match std::env::var("XCURSOR_SIZE") {
                Ok(value) => value.parse::<u32>()?,
                Err(std::env::VarError::NotPresent) => 24,
                Err(error) => return Err(error.into()),
            },
        };
        if size == 0 {
            return Err(io::Error::other("XCURSOR_SIZE must be positive").into());
        }
        let default_frames = Self::load_icon_frames(&theme, size, Default)?;
        let icons = [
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
        let mut shapes = HashMap::from([(Default, default_frames)]);
        for icon in icons {
            match Self::load_icon_frames(&theme, size, icon) {
                Ok(frames) => {
                    shapes.insert(icon, frames);
                }
                Err(error) => {
                    log::debug!(
                        "Cursor theme {:?} missing {}: {error}; using default fallback",
                        resolved_theme,
                        icon.name()
                    );
                }
            }
        }
        Ok(Self {
            shapes,
            current: None,
            tablets: HashMap::new(),
        })
    }

    fn load_icon_frames(
        theme: &xcursor::CursorTheme,
        size: u32,
        icon: CursorIcon,
    ) -> Result<Vec<Frame>> {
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
                return Err(
                    io::Error::other(format!("invalid cursor frame {}", path.display())).into(),
                );
            }
            let argb: Arc<[u8]> = Arc::from(image.pixels_rgba.as_slice());
            let memory = MemoryBuffer::from_slice(&argb, Fourcc::Argb8888, (width, height));
            frames.push(Frame {
                key: NEXT_CURSOR_KEY.fetch_add(1, Ordering::Relaxed),
                width: image.width,
                height: image.height,
                argb,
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
        Ok(frames)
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
        configuration: afar_core::wayland::OutputConfiguration,
        renderer: &mut GlesRenderer,
    ) -> Result<(CursorElements, Option<Duration>)> {
        let mut elements = CursorElements::default();
        let mut next = None;
        if let (CursorImage::Named(icon), Some(position)) =
            (server.cursor_image(), server.cursor_position())
        {
            let (element, hardware, wake) = Self::prepare_shape(
                &self.shapes,
                &mut self.current,
                *icon,
                position,
                configuration,
                renderer,
            )?;
            if Rectangle::from_size(configuration.oriented_size())
                .overlaps(element.geometry(configuration.scale.into()))
            {
                elements.pointer = Some(element);
                elements.hardware_pointer = Some(hardware);
                next = wake;
            }
        } else {
            self.current = None;
        }
        self.tablets.retain(|descriptor, _| {
            server
                .tablet_cursors()
                .any(|(tool, _, _)| descriptor == tool)
        });
        for (descriptor, icon, position) in server.tablet_cursors() {
            let current = self.tablets.entry(descriptor.clone()).or_default();
            let (element, _, wake) = Self::prepare_shape(
                &self.shapes,
                current,
                icon,
                position,
                configuration,
                renderer,
            )?;
            if Rectangle::from_size(configuration.oriented_size())
                .overlaps(element.geometry(configuration.scale.into()))
            {
                elements.tablets.push(element);
                if let Some(wake) = wake {
                    next = Some(next.map_or(wake, |old| old.min(wake)));
                }
            }
        }
        Ok((elements, next))
    }

    fn prepare_shape(
        shapes: &HashMap<CursorIcon, Vec<Frame>>,
        current: &mut Option<(CursorIcon, Instant)>,
        icon: CursorIcon,
        position: Point<f64, Logical>,
        configuration: afar_core::wayland::OutputConfiguration,
        renderer: &mut GlesRenderer,
    ) -> Result<(
        MemoryRenderBufferRenderElement<GlesRenderer>,
        HardwareCursorBitmap,
        Option<Duration>,
    )> {
        let now = Instant::now();
        if !current.is_some_and(|(current, _)| current == icon) {
            *current = Some((icon, now));
        }
        let frames = shapes
            .get(&icon)
            .unwrap_or_else(|| &shapes[&CursorIcon::Default]);
        let (index, next) = if frames.len() == 1 {
            (0, None)
        } else {
            let cycle: Duration = frames.iter().map(|frame| frame.delay).sum();
            let mut elapsed = (now - current.unwrap().1).as_nanos() % cycle.as_nanos();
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

        let scale = configuration.scale;
        let location = Point::<f64, Logical>::from((
            position.x - frame.hotspot.0 - f64::from(configuration.location.x),
            position.y - frame.hotspot.1 - f64::from(configuration.location.y),
        ))
        .to_physical(scale);
        let hardware = HardwareCursorBitmap {
            key: frame.key,
            width: frame.width,
            height: frame.height,
            argb: Arc::clone(&frame.argb),
            location: location.to_i32_round(),
            scale,
        };
        Ok((
            MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                location,
                &frame.buffer,
                None,
                None,
                None,
                Kind::Cursor,
            )?,
            hardware,
            next,
        ))
    }
}
