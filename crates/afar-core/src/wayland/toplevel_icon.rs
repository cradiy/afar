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
    size: u32,
    scale: u32,
    pixels: Arc<[u32]>,
}
impl IconImage {
    pub fn size(&self) -> u32 {
        self.size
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
    sequence: u64,
}
impl Icons {
    pub fn new(display: &DisplayHandle) -> io::Result<Self> {
        Ok(Self {
            _manager: XdgToplevelIconManager::new::<State>(display),
            renderer: PixmanRenderer::new().map_err(io::Error::other)?,
            snapshots: HashMap::new(),
            budgets: HashMap::new(),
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
                size: size as u32,
                scale,
                pixels,
            });
        }
        let icon = Arc::new(icon);
        self.snapshots.insert(resource.id(), Arc::downgrade(&icon));
        Ok(Some(icon))
    }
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
        let icon = with_states(surface, |states| {
            states.cached_state.get::<PendingIcon>().current().0.clone()
        });
        if window.icon.as_ref().map(|icon| icon.id) != icon.as_ref().map(|icon| icon.id) {
            window.icon = icon;
            let id = window.id.clone();
            self.observe_window(&id, WindowChange::Full);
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
