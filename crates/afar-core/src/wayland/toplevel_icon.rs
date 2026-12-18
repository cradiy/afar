use std::{
    collections::HashMap,
    fmt, io,
    sync::{
        Arc, Weak,
        atomic::{AtomicUsize, Ordering},
    },
};

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{ExportMem, ImportMemWl, pixman::PixmanRenderer},
    },
    reexports::{
        wayland_protocols::xdg::{
            shell::server::xdg_toplevel::XdgToplevel,
            toplevel_icon::v1::server::xdg_toplevel_icon_v1::Error as ProtocolError,
        },
        wayland_server::{
            DisplayHandle, Resource,
            backend::{ClientId, ObjectId},
        },
    },
    utils::Rectangle,
    wayland::{
        compositor::{Cacheable, with_states},
        shm::with_buffer_contents,
        xdg_toplevel_icon::{
            ToplevelIconCachedState, XdgToplevelIconHandler, XdgToplevelIconManager,
        },
    },
};

use super::{State, Window, WindowChange, WlSurface};

const MAX_ICON_BYTES: usize = 4 * 1024 * 1024;
const MAX_CLIENT_BYTES: usize = 32 * 1024 * 1024;
const MAX_BUFFERS: usize = 32;
const MAX_X11_ICON_CARDINALS: u32 = (MAX_ICON_BYTES / 4) as u32;
const MAX_X11_ICON_DIMENSION: u32 = 1024;

/// Immutable per-window icon data, independent of the client's SHM storage.
pub struct WindowIcon {
    id: u64,
    name: Option<String>,
    images: Vec<IconImage>,
    budget: Arc<AtomicUsize>,
    bytes: usize,
}
impl fmt::Debug for WindowIcon {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WindowIcon")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("images", &self.images.len())
            .finish()
    }
}
impl Drop for WindowIcon {
    fn drop(&mut self) {
        self.budget.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}
impl WindowIcon {
    pub fn id(&self) -> u64 {
        self.id
    }
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }
    pub fn images(&self) -> &[IconImage] {
        &self.images
    }
}

pub struct IconImage {
    width: u32,
    height: u32,
    scale: u32,
    pixels: Arc<[u32]>,
}
impl IconImage {
    pub fn size(&self) -> u32 {
        self.width.max(self.height)
    }
    pub fn width(&self) -> u32 {
        self.width
    }
    pub fn height(&self) -> u32 {
        self.height
    }
    pub fn scale(&self) -> u32 {
        self.scale
    }
    /// Packed, premultiplied 0xAARRGGBB pixels, in top-to-bottom row order.
    pub fn pixels(&self) -> &[u32] {
        &self.pixels
    }
}

#[derive(Clone, Default)]
struct PendingIcon(Option<Arc<WindowIcon>>);
impl Cacheable for PendingIcon {
    fn commit(&mut self, _: &DisplayHandle) -> Self {
        self.clone()
    }
    fn merge_into(self, into: &mut Self, _: &DisplayHandle) {
        *into = self;
    }
}

pub(super) struct Icons {
    _manager: XdgToplevelIconManager,
    renderer: PixmanRenderer,
    snapshots: HashMap<ObjectId, Weak<WindowIcon>>,
    budgets: HashMap<ClientId, Arc<AtomicUsize>>,
    x11_budget: Arc<AtomicUsize>,
    sequence: u64,
}
impl Icons {
    pub fn new(display: &DisplayHandle) -> io::Result<Self> {
        Ok(Self {
            _manager: XdgToplevelIconManager::new::<State>(display),
            renderer: PixmanRenderer::new().map_err(io::Error::other)?,
            snapshots: HashMap::new(),
            budgets: HashMap::new(),
            x11_budget: Arc::default(),
            sequence: 0,
        })
    }
    pub fn retire(&mut self, disconnected: &[ClientId]) {
        for client in disconnected {
            self.budgets.remove(client);
        }
        self.snapshots
            .retain(|_, snapshot| snapshot.strong_count() != 0);
    }
    fn snapshot(
        &mut self,
        source: &ToplevelIconCachedState,
    ) -> Result<Option<Arc<WindowIcon>>, IconError> {
        let Some(resource) = source.icon() else {
            return Ok(None);
        };
        self.snapshots
            .retain(|_, snapshot| snapshot.strong_count() != 0);
        if let Some(snapshot) = self.snapshots.get(&resource.id()).and_then(Weak::upgrade) {
            return Ok(Some(snapshot));
        }
        let name = source
            .icon_name()
            .filter(|name| !name.is_empty())
            .map(str::to_owned);
        if name.is_none() && source.buffers().is_empty() {
            return Ok(None);
        }
        if source.buffers().len() > MAX_BUFFERS {
            return Err(IconError::Limit("too many icon buffers"));
        }
        let mut bytes = name.as_ref().map_or(0, String::len);
        let mut layouts = Vec::with_capacity(source.buffers().len());
        for (buffer, scale) in source.buffers() {
            let layout = with_buffer_contents(buffer, |_, _, layout| layout)
                .map_err(|error| IconError::Pixels(error.to_string()))?;
            let size = usize::try_from(layout.width)
                .map_err(|_| IconError::Pixels("invalid icon size".into()))?;
            bytes = size
                .checked_mul(size)
                .and_then(|size| size.checked_mul(4))
                .and_then(|size| bytes.checked_add(size))
                .ok_or(IconError::Limit("icon dimensions overflow"))?;
            if bytes > MAX_ICON_BYTES {
                return Err(IconError::Limit("icon exceeds the 4 MiB pixel budget"));
            }
            let scale = u32::try_from(*scale)
                .ok()
                .filter(|scale| *scale > 0)
                .ok_or_else(|| IconError::Pixels("icon scale must be positive".into()))?;
            layouts.push((layout.width, scale));
        }
        let client = resource
            .client()
            .expect("snapshot is built while dispatching its live client");
        let budget = self.budgets.entry(client.id()).or_default().clone();
        if budget.load(Ordering::Relaxed) > MAX_CLIENT_BYTES - bytes {
            return Err(IconError::Limit("client exceeds the 32 MiB icon budget"));
        }
        budget.fetch_add(bytes, Ordering::Relaxed);
        self.sequence = self
            .sequence
            .checked_add(1)
            .expect("icon sequence exhausted");
        let mut icon = WindowIcon {
            id: self.sequence,
            name,
            images: Vec::with_capacity(layouts.len()),
            budget,
            bytes,
        };
        for ((buffer, _), (size, scale)) in source.buffers().iter().zip(layouts) {
            let texture = self
                .renderer
                .import_shm_buffer(buffer, None, &[])
                .map_err(|error| IconError::Pixels(error.to_string()))?;
            let mapping = self
                .renderer
                .copy_texture(
                    &texture,
                    Rectangle::from_size((size, size).into()),
                    Fourcc::Argb8888,
                )
                .map_err(|error| IconError::Pixels(error.to_string()))?;
            let pixels = self
                .renderer
                .map_texture(&mapping)
                .map_err(|error| IconError::Pixels(error.to_string()))?
                .as_chunks::<4>()
                .0
                .iter()
                .map(|pixel| u32::from_ne_bytes(*pixel))
                .collect::<Vec<_>>()
                .into();
            icon.images.push(IconImage {
                width: size as u32,
                height: size as u32,
                scale,
                pixels,
            });
        }
        let icon = Arc::new(icon);
        self.snapshots.insert(resource.id(), Arc::downgrade(&icon));
        Ok(Some(icon))
    }

    pub(super) fn read_shm_argb8888(
        &mut self,
        buffer: &smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer,
        width: i32,
        height: i32,
    ) -> Option<Vec<u8>> {
        if width <= 0 || height <= 0 {
            return None;
        }
        let texture = self.renderer.import_shm_buffer(buffer, None, &[]).ok()?;
        let mapping = self
            .renderer
            .copy_texture(
                &texture,
                Rectangle::from_size((width, height).into()),
                Fourcc::Argb8888,
            )
            .ok()?;
        let pixels = self.renderer.map_texture(&mapping).ok()?;
        Some(pixels.to_vec())
    }

    pub(super) fn snapshot_x11(
        &mut self,
        data: &[u32],
        existing: Option<&Arc<WindowIcon>>,
    ) -> Option<Arc<WindowIcon>> {
        let (images, total_bytes) = parse_net_wm_icon(data);
        if images.is_empty() {
            return None;
        }
        if let Some(prev) = existing
            && prev.name.is_none()
            && prev.images.len() == images.len()
            && prev.images.iter().zip(&images).all(|(a, b)| {
                a.width == b.width
                    && a.height == b.height
                    && a.scale == b.scale
                    && a.pixels.as_ref() == b.pixels.as_ref()
            })
        {
            return Some(Arc::clone(prev));
        }
        let old_bytes = existing.map_or(0, |icon| icon.bytes);
        let current = self
            .x11_budget
            .load(Ordering::Relaxed)
            .saturating_sub(old_bytes);
        if current > MAX_CLIENT_BYTES.saturating_sub(total_bytes) {
            log::warn!("X11 window icon exceeds the 32 MiB shared icon budget");
            return None;
        }
        self.x11_budget.fetch_add(total_bytes, Ordering::Relaxed);
        self.sequence = self
            .sequence
            .checked_add(1)
            .expect("icon sequence exhausted");
        Some(Arc::new(WindowIcon {
            id: self.sequence,
            name: None,
            images,
            budget: self.x11_budget.clone(),
            bytes: total_bytes,
        }))
    }
}

fn premultiply_argb(pixel: u32) -> u32 {
    let a = (pixel >> 24) & 0xff;
    match a {
        0 => 0,
        0xff => pixel,
        _ => {
            let r = (((pixel >> 16) & 0xff) * a + 127) / 255;
            let g = (((pixel >> 8) & 0xff) * a + 127) / 255;
            let b = ((pixel & 0xff) * a + 127) / 255;
            (a << 24) | (r << 16) | (g << 8) | b
        }
    }
}

fn parse_net_wm_icon(data: &[u32]) -> (Vec<IconImage>, usize) {
    let mut images: Vec<IconImage> = Vec::new();
    let mut total_bytes = 0usize;
    let mut cursor = 0usize;
    while cursor + 2 <= data.len() {
        let width = data[cursor];
        let height = data[cursor + 1];
        cursor += 2;
        if width == 0
            || height == 0
            || width > MAX_X11_ICON_DIMENSION
            || height > MAX_X11_ICON_DIMENSION
        {
            break;
        }
        let Some(pixel_count) = usize::try_from(width)
            .ok()
            .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
        else {
            break;
        };
        if cursor
            .checked_add(pixel_count)
            .is_none_or(|end| end > data.len())
        {
            break;
        }
        let Some(entry_bytes) = pixel_count.checked_mul(4) else {
            break;
        };
        let raw_pixels = &data[cursor..cursor + pixel_count];
        cursor += pixel_count;

        if let Some(existing) = images
            .iter_mut()
            .find(|img| img.width == width && img.height == height)
        {
            let prev_bytes = existing.pixels.len() * 4;
            if total_bytes - prev_bytes + entry_bytes <= MAX_ICON_BYTES {
                existing.pixels = raw_pixels.iter().copied().map(premultiply_argb).collect();
                total_bytes = total_bytes - prev_bytes + entry_bytes;
            }
            continue;
        }

        if images.len() >= MAX_BUFFERS {
            break;
        }
        if total_bytes.saturating_add(entry_bytes) > MAX_ICON_BYTES {
            continue;
        }
        let pixels: Arc<[u32]> = raw_pixels.iter().copied().map(premultiply_argb).collect();
        images.push(IconImage {
            width,
            height,
            scale: 1,
            pixels,
        });
        total_bytes += entry_bytes;
    }
    (images, total_bytes)
}
enum IconError {
    Limit(&'static str),
    Pixels(String),
}

impl Window {
    pub fn icon(&self) -> Option<&Arc<WindowIcon>> {
        self.icon.as_ref()
    }
}
impl State {
    pub(super) fn commit_icon(&mut self, surface: &WlSurface) {
        let Some(window) = self.windows.get_mut(&surface.id()) else {
            return;
        };
        if window.native().is_none() {
            return;
        }
        let icon = with_states(surface, |states| {
            if !states.cached_state.has::<PendingIcon>() {
                return None;
            }
            states.cached_state.get::<PendingIcon>().current().0.clone()
        });
        if window.icon.as_ref().map(|icon| icon.id) != icon.as_ref().map(|icon| icon.id) {
            window.icon = icon;
            window.metadata_generation = window.metadata_generation.wrapping_add(1);
            let id = window.id.clone();
            self.observe_window(&id, WindowChange::Full);
        }
    }
    pub(super) fn refresh_x11_icon(&mut self, surface: &ObjectId) {
        let Some(window) = self.windows.get(surface) else {
            return;
        };
        let Some(x11) = window.x11().cloned() else {
            return;
        };
        let id = window.id.clone();
        let existing = window.icon.clone();
        let Some(raw) = self.xwm_result(x11.read_net_wm_icon(MAX_X11_ICON_CARDINALS)) else {
            return;
        };
        let next = raw
            .as_deref()
            .and_then(|data| self.icons.snapshot_x11(data, existing.as_ref()));
        if existing.as_ref().map(|icon| icon.id) != next.as_ref().map(|icon| icon.id) {
            let window = self.windows.get_mut(surface).unwrap();
            window.icon = next;
            window.metadata_generation = window.metadata_generation.wrapping_add(1);
            self.observe_window(&id, WindowChange::Full);
            self.output_update = true;
        }
    }
    pub(super) fn clear_icon(&mut self, surface: &WlSurface) {
        with_states(surface, |states| {
            let mut icon = states.cached_state.get::<PendingIcon>();
            *icon.current() = PendingIcon::default();
            *icon.pending() = PendingIcon::default();
            let mut protocol = states.cached_state.get::<ToplevelIconCachedState>();
            *protocol.current() = ToplevelIconCachedState::default();
            *protocol.pending() = ToplevelIconCachedState::default();
        });
    }
}
impl XdgToplevelIconHandler for State {
    fn set_icon(&mut self, toplevel: XdgToplevel, surface: WlSurface) {
        let source = with_states(&surface, |states| {
            std::mem::take(
                states
                    .cached_state
                    .get::<ToplevelIconCachedState>()
                    .pending(),
            )
        });
        if !self.windows.get(&surface.id()).is_some_and(|window| {
            window
                .native()
                .is_some_and(|native| native.xdg_toplevel() == &toplevel)
        }) {
            return;
        }
        match self.icons.snapshot(&source) {
            Ok(icon) => with_states(&surface, |states| {
                states.cached_state.get::<PendingIcon>().pending().0 = icon
            }),
            Err(IconError::Limit(message)) => {
                let display = DisplayHandle::from(
                    surface
                        .handle()
                        .upgrade()
                        .expect("live icon request has a display"),
                );
                super::post_no_memory(&display, toplevel.client().unwrap().id(), message.into());
            }
            Err(IconError::Pixels(message)) => {
                source
                    .icon()
                    .unwrap()
                    .post_error(ProtocolError::InvalidBuffer, message);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::reexports::wayland_server::Display;

    #[test]
    fn premultiply_and_parse_net_wm_icon_handles_multi_frame_duplicates_and_truncation() {
        assert_eq!(premultiply_argb(0x00abcdef), 0);
        assert_eq!(premultiply_argb(0xff123456), 0xff123456);
        assert_eq!(premultiply_argb(0x80ff8040), 0x80804020);

        let mut data = vec![
            // Frame 1: 2x2 (will be replaced by Frame 3 with same dimensions)
            2, 2, 0xff010203, 0xff040506, 0xff070809, 0xff0a0b0c,
            // Frame 2: 3x1 non-square with translucent & transparent pixels
            3, 1, 0x80ff8040, 0x00ffffff, 0xff112233,
            // Frame 3: duplicate 2x2 overrides Frame 1
            2, 2, 0xff102030, 0xff405060, 0xff708090, 0xffa0b0c0,
            // Oversized 1024x1024 + truncated trailer is bypassed/stopped cleanly:
            // here 0x0 width terminates parsing and preserves Frames 1-3.
            0, 4,
        ];
        // Include trailing garbage after 0-width sentinel to ensure stop semantics.
        data.extend_from_slice(&[1, 1, 0xffffffff]);

        let (images, total_bytes) = parse_net_wm_icon(&data);
        assert_eq!(images.len(), 2);
        assert_eq!((images[0].width(), images[0].height()), (2, 2));
        assert_eq!(images[0].size(), 2);
        assert_eq!(
            images[0].pixels(),
            &[0xff102030, 0xff405060, 0xff708090, 0xffa0b0c0]
        );
        assert_eq!((images[1].width(), images[1].height()), (3, 1));
        assert_eq!(images[1].size(), 3);
        assert_eq!(images[1].pixels(), &[0x80804020, 0x00000000, 0xff112233]);
        assert_eq!(total_bytes, (4 + 3) * 4);
    }

    #[test]
    fn parse_net_wm_icon_skips_oversized_frame_and_keeps_smaller_following_frame() {
        // 1024x1023 leaves 4096 bytes of budget under the 4 MiB per-icon limit.
        let mut data = vec![1024, 1023];
        data.resize(2 + 1024 * 1023, 0xff223344);
        // 64x64 needs 16384 bytes and must be skipped rather than stopping parsing.
        data.extend_from_slice(&[64, 64]);
        data.resize(data.len() + 64 * 64, 0xffffffff);
        // 1x2 needs 8 bytes and fits in the remaining budget.
        data.extend_from_slice(&[1, 2, 0xffaa0000, 0xff00aa00]);

        let (images, total_bytes) = parse_net_wm_icon(&data);
        assert_eq!(images.len(), 2);
        assert_eq!((images[0].width(), images[0].height()), (1024, 1023));
        assert_eq!((images[1].width(), images[1].height()), (1, 2));
        assert_eq!(images[1].pixels(), &[0xffaa0000, 0xff00aa00]);
        assert_eq!(total_bytes, 1024 * 1023 * 4 + 8);
    }

    #[test]
    fn snapshot_x11_deduplicates_identical_data_and_releases_budget_on_drop() {
        let display: Display<State> = Display::new().unwrap();
        let mut icons = Icons::new(&display.handle()).unwrap();
        let raw = [2, 2, 0xff112233, 0xff445566, 0xff778899, 0xffaabbcc];

        let first = icons.snapshot_x11(&raw, None).unwrap();
        assert_eq!(icons.x11_budget.load(Ordering::Relaxed), 16);

        let same = icons.snapshot_x11(&raw, Some(&first)).unwrap();
        assert_eq!(same.id(), first.id());
        assert_eq!(icons.x11_budget.load(Ordering::Relaxed), 16);

        let updated = [1, 2, 0xff010203, 0xff040506];
        let next = icons.snapshot_x11(&updated, Some(&first)).unwrap();
        assert_ne!(next.id(), first.id());
        assert_eq!(icons.x11_budget.load(Ordering::Relaxed), 16 + 8);

        drop(same);
        drop(first);
        assert_eq!(icons.x11_budget.load(Ordering::Relaxed), 8);
        drop(next);
        assert_eq!(icons.x11_budget.load(Ordering::Relaxed), 0);
    }
}
