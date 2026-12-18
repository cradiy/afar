use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};

use smithay::{
    backend::{
        allocator::{Buffer as _, Fourcc},
        renderer::utils::RendererSurfaceStateUserData,
    },
    reexports::{
        wayland_protocols::wp::color_representation::v1::server::{
            wp_color_representation_manager_v1::{self as manager, WpColorRepresentationManagerV1},
            wp_color_representation_surface_v1::{self as surface, WpColorRepresentationSurfaceV1},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum, Weak,
            backend::{ClientId, GlobalId},
            protocol::{wl_shm, wl_surface::WlSurface},
        },
    },
    wayland::{
        compositor::{
            Cacheable, SurfaceData, TraversalAction, with_states, with_surface_tree_downward,
        },
        dmabuf::get_dmabuf,
        shm::with_buffer_contents,
    },
};

use super::State;

/// Double-buffered color representation metadata committed on a `wl_surface`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ColorRepresentationCachedState {
    pub alpha_mode: Option<surface::AlphaMode>,
    pub coefficients_and_range: Option<(surface::Coefficients, surface::Range)>,
    pub chroma_location: Option<surface::ChromaLocation>,
}

impl Cacheable for ColorRepresentationCachedState {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        *self
    }

    fn merge_into(self, into: &mut Self, _dh: &DisplayHandle) {
        *into = self;
    }
}

#[derive(Default)]
struct ColorRepresentationSurfaceData {
    resource: Mutex<Option<WpColorRepresentationSurfaceV1>>,
}

pub(super) struct ColorRepresentationUserData {
    surface: Weak<WlSurface>,
    detached: AtomicBool,
}

pub(super) struct ColorRepresentationState {
    _global: GlobalId,
    active_surfaces: usize,
}

impl ColorRepresentationState {
    pub(super) fn new(display: &DisplayHandle) -> Self {
        Self {
            _global: display.create_global::<State, WpColorRepresentationManagerV1, _>(1, ()),
            active_surfaces: 0,
        }
    }
}

#[cfg(test)]
pub(crate) fn surface_color_representation(surface: &WlSurface) -> ColorRepresentationCachedState {
    with_states(surface, |states| {
        if !states
            .cached_state
            .has::<ColorRepresentationCachedState>()
        {
            return ColorRepresentationCachedState::default();
        }
        *states
            .cached_state
            .get::<ColorRepresentationCachedState>()
            .current()
    })
}

fn classify_fourcc(code: Fourcc) -> (bool, bool) {
    match code {
        Fourcc::Nv12
        | Fourcc::Nv21
        | Fourcc::Nv15
        | Fourcc::Yuv420
        | Fourcc::Yvu420
        | Fourcc::P010
        | Fourcc::P012
        | Fourcc::P016
        | Fourcc::Yuv420_8bit
        | Fourcc::Yuv420_10bit
        | Fourcc::Y0l0
        | Fourcc::Y0l2 => (false, true),
        Fourcc::Ayuv
        | Fourcc::Nv16
        | Fourcc::Nv61
        | Fourcc::Nv24
        | Fourcc::Nv42
        | Fourcc::P210
        | Fourcc::Q401
        | Fourcc::Q410
        | Fourcc::Uyvy
        | Fourcc::Vuy888
        | Fourcc::Vuy101010
        | Fourcc::Vyuy
        | Fourcc::Xvyu12_16161616
        | Fourcc::Xvyu16161616
        | Fourcc::Xvyu2101010
        | Fourcc::Xyuv8888
        | Fourcc::Y210
        | Fourcc::Y212
        | Fourcc::Y216
        | Fourcc::Y410
        | Fourcc::Y412
        | Fourcc::Y416
        | Fourcc::Yuv410
        | Fourcc::Yuv411
        | Fourcc::Yuv422
        | Fourcc::Yuv444
        | Fourcc::Yuyv
        | Fourcc::Yvu410
        | Fourcc::Yvu411
        | Fourcc::Yvu422
        | Fourcc::Yvu444
        | Fourcc::Yvyu => (false, false),
        _ => (true, false),
    }
}

fn classify_shm_format(format: wl_shm::Format) -> (bool, bool) {
    match format {
        wl_shm::Format::Argb8888 | wl_shm::Format::Xrgb8888 => (true, false),
        other => Fourcc::try_from(other as u32).map_or((true, false), classify_fourcc),
    }
}

fn validate_surface(states: &SurfaceData) -> bool {
    if !states
        .cached_state
        .has::<ColorRepresentationCachedState>()
    {
        return true;
    }
    let current = *states
        .cached_state
        .get::<ColorRepresentationCachedState>()
        .current();
    if current.coefficients_and_range.is_none() && current.chroma_location.is_none() {
        return true;
    }
    let resource = states
        .data_map
        .get::<ColorRepresentationSurfaceData>()
        .and_then(|data| data.resource.lock().unwrap().clone());
    let Some(buffer) = states
        .data_map
        .get::<RendererSurfaceStateUserData>()
        .and_then(|state| state.lock().unwrap().buffer().cloned())
    else {
        return true;
    };
    let (is_rgb, is_ycbcr_420) = if let Ok(dmabuf) = get_dmabuf(&buffer) {
        classify_fourcc(dmabuf.format().code)
    } else if let Ok(format) = with_buffer_contents(&buffer, |_, _, spec| spec.format) {
        classify_shm_format(format)
    } else {
        // Single-pixel buffers represent RGBA values.
        (true, false)
    };
    if let Some((coeffs, _)) = current.coefficients_and_range {
        let compatible = match coeffs {
            surface::Coefficients::Identity => is_rgb,
            _ => !is_rgb,
        };
        if !compatible {
            if let Some(resource) = resource.filter(Resource::is_alive) {
                resource.post_error(
                    surface::Error::PixelFormat,
                    "committed buffer pixel format is incompatible with coefficients and range",
                );
            }
            return false;
        }
    }
    if current.chroma_location.is_some() && !is_ycbcr_420 {
        if let Some(resource) = resource.filter(Resource::is_alive) {
            resource.post_error(
                surface::Error::PixelFormat,
                "chroma location requires a 4:2:0 YCbCr pixel format",
            );
        }
        return false;
    }
    true
}

impl State {
    /// Validates committed `wp_color_representation_v1` metadata against
    /// attached buffer formats across the surface tree. Returns `false` if a
    /// protocol error was posted.
    pub(super) fn validate_color_representation(&self, root: &WlSurface) -> bool {
        if self.color_representation.active_surfaces == 0 {
            return true;
        }
        let mut valid = true;
        with_surface_tree_downward(
            root,
            (),
            |_, _, _| TraversalAction::DoChildren(()),
            |_, states, _| {
                if valid && !validate_surface(states) {
                    valid = false;
                }
            },
            |_, _, _| true,
        );
        valid
    }
}

fn live_surface(
    data: &ColorRepresentationUserData,
    resource: &WpColorRepresentationSurfaceV1,
) -> Option<WlSurface> {
    match data.surface.upgrade() {
        Ok(surface) if surface.is_alive() => Some(surface),
        _ => {
            resource.post_error(
                surface::Error::Inert,
                "wl_surface for wp_color_representation_surface_v1 has been destroyed",
            );
            None
        }
    }
}

fn detach_surface_object(
    state: &mut State,
    data: &ColorRepresentationUserData,
    resource: &WpColorRepresentationSurfaceV1,
) {
    if data.detached.swap(true, Ordering::Relaxed) {
        return;
    }
    state.color_representation.active_surfaces =
        state.color_representation.active_surfaces.saturating_sub(1);
    if let Ok(surface) = data.surface.upgrade()
        && surface.is_alive()
    {
        with_states(&surface, |states| {
            if let Some(surface_data) = states.data_map.get::<ColorRepresentationSurfaceData>() {
                let mut slot = surface_data.resource.lock().unwrap();
                if slot
                    .as_ref()
                    .is_some_and(|current| current.id() == resource.id())
                {
                    *slot = None;
                }
            }
            *states
                .cached_state
                .get::<ColorRepresentationCachedState>()
                .pending() = ColorRepresentationCachedState::default();
        });
    }
}

impl GlobalDispatch<WpColorRepresentationManagerV1, ()> for State {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<WpColorRepresentationManagerV1>,
        _: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let manager = data_init.init(resource, ());
        manager.supported_alpha_mode(surface::AlphaMode::PremultipliedElectrical);
        manager.supported_coefficients_and_ranges(
            surface::Coefficients::Identity,
            surface::Range::Full,
        );
        manager.done();
    }
}

impl Dispatch<WpColorRepresentationManagerV1, ()> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        manager: &WpColorRepresentationManagerV1,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            manager::Request::GetSurface { id, surface } => {
                let already_exists = with_states(&surface, |states| {
                    states
                        .data_map
                        .insert_if_missing_threadsafe(ColorRepresentationSurfaceData::default);
                    let data = states
                        .data_map
                        .get::<ColorRepresentationSurfaceData>()
                        .unwrap();
                    let slot = data.resource.lock().unwrap();
                    slot.as_ref().is_some_and(Resource::is_alive)
                });
                if already_exists {
                    manager.post_error(
                        manager::Error::SurfaceExists,
                        "wl_surface already has a wp_color_representation_surface_v1 object",
                    );
                    return;
                }
                let resource = data_init.init(
                    id,
                    ColorRepresentationUserData {
                        surface: surface.downgrade(),
                        detached: AtomicBool::new(false),
                    },
                );
                with_states(&surface, |states| {
                    states
                        .data_map
                        .insert_if_missing_threadsafe(ColorRepresentationSurfaceData::default);
                    let data = states
                        .data_map
                        .get::<ColorRepresentationSurfaceData>()
                        .unwrap();
                    *data.resource.lock().unwrap() = Some(resource);
                });
                state.color_representation.active_surfaces += 1;
            }
            manager::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<WpColorRepresentationSurfaceV1, ColorRepresentationUserData> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        resource: &WpColorRepresentationSurfaceV1,
        request: surface::Request,
        data: &ColorRepresentationUserData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        match request {
            surface::Request::SetAlphaMode { alpha_mode } => {
                let Some(surface) = live_surface(data, resource) else {
                    return;
                };
                if alpha_mode != WEnum::Value(surface::AlphaMode::PremultipliedElectrical) {
                    resource.post_error(
                        surface::Error::AlphaMode,
                        "unsupported alpha mode",
                    );
                    return;
                }
                with_states(&surface, |states| {
                    states
                        .cached_state
                        .get::<ColorRepresentationCachedState>()
                        .pending()
                        .alpha_mode = Some(surface::AlphaMode::PremultipliedElectrical);
                });
            }
            surface::Request::SetCoefficientsAndRange {
                coefficients,
                range,
            } => {
                let Some(surface) = live_surface(data, resource) else {
                    return;
                };
                if coefficients != WEnum::Value(surface::Coefficients::Identity)
                    || range != WEnum::Value(surface::Range::Full)
                {
                    resource.post_error(
                        surface::Error::Coefficients,
                        "unsupported matrix coefficients and range combination",
                    );
                    return;
                }
                with_states(&surface, |states| {
                    states
                        .cached_state
                        .get::<ColorRepresentationCachedState>()
                        .pending()
                        .coefficients_and_range =
                        Some((surface::Coefficients::Identity, surface::Range::Full));
                });
            }
            surface::Request::SetChromaLocation { chroma_location } => {
                let Some(surface) = live_surface(data, resource) else {
                    return;
                };
                let WEnum::Value(loc) = chroma_location else {
                    resource.post_error(
                        surface::Error::ChromaLocation,
                        "invalid chroma location",
                    );
                    return;
                };
                with_states(&surface, |states| {
                    states
                        .cached_state
                        .get::<ColorRepresentationCachedState>()
                        .pending()
                        .chroma_location = Some(loc);
                });
            }
            surface::Request::Destroy => {
                detach_surface_object(state, data, resource);
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _: ClientId,
        resource: &WpColorRepresentationSurfaceV1,
        data: &ColorRepresentationUserData,
    ) {
        detach_surface_object(state, data, resource);
    }
}
