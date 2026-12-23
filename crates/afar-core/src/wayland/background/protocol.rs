use std::sync::{Arc, Mutex};

use afar_protocols::afar_backdrop::server::{
    afar_backdrop_manager_v1::{self as manager, AfarBackdropManagerV1},
    afar_backdrop_region_v1::{self as region, AfarBackdropRegionV1},
    afar_backdrop_surface_v1::{self as surface_ctrl, AfarBackdropSurfaceV1},
};
use smithay::{
    reexports::wayland_server::{
        Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum, Weak,
        backend::{ClientId, GlobalId, ObjectId},
        protocol::wl_surface::WlSurface,
    },
    utils::{Logical, Rectangle},
    wayland::compositor::{self, Cacheable},
};

use super::{BackdropMaterial, BevelProfile, State};

pub(super) const MAX_BACKDROP_REGIONS: usize = 32;
pub(super) const MAX_BLUR_RADIUS: f64 = 48.0;
pub(super) const MAX_BEVEL_WIDTH: f64 = 64.0;
pub(super) const MAX_REFRACTION: f64 = 32.0;
pub(super) const MAX_DISPERSION: f64 = 8.0;
pub(super) const MAX_COLOR_SCALE: f64 = 2.5;
pub(super) const MAX_CORNER_EXPONENT: f64 = 8.0;
pub(super) const MAX_RIM_WIDTH: f64 = 32.0;
pub(super) const MAX_NOISE: f64 = 0.25;

pub(super) fn full_capabilities() -> manager::Capability {
    manager::Capability::Blur
        | manager::Capability::Refraction
        | manager::Capability::Dispersion
        | manager::Capability::ColorAdjust
        | manager::Capability::Specular
        | manager::Capability::PerCornerRadius
        | manager::Capability::Noise
}

/// Snapshot of one configured `afar_backdrop_region_v1` in surface-local logical coordinates.
#[derive(Debug, Clone, PartialEq)]
pub(in crate::wayland) struct BackdropRegionSpec {
    pub rect: Rectangle<f64, Logical>,
    pub material: BackdropMaterial,
}

/// Double-buffered `afar_backdrop_v1` state stored on each `wl_surface`.
#[derive(Debug, Clone, Default)]
pub(in crate::wayland) struct AfarBackdropSurfaceCachedState {
    pub regions: Vec<BackdropRegionSpec>,
    dirty: bool,
}

impl Cacheable for AfarBackdropSurfaceCachedState {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        let committed = Self {
            regions: if self.dirty {
                self.regions.clone()
            } else {
                Vec::new()
            },
            dirty: self.dirty,
        };
        self.dirty = false;
        committed
    }

    fn merge_into(self, into: &mut Self, _dh: &DisplayHandle) {
        if self.dirty {
            into.regions = self.regions;
            into.dirty = true;
        }
    }
}

#[derive(Debug)]
struct BackdropRegionDraft {
    rect: Option<Rectangle<f64, Logical>>,
    material: BackdropMaterial,
}

impl Default for BackdropRegionDraft {
    fn default() -> Self {
        Self {
            rect: None,
            material: BackdropMaterial::neutral(),
        }
    }
}

#[derive(Debug)]
pub struct AfarBackdropRegionUserData(Mutex<BackdropRegionDraft>);

impl AfarBackdropRegionUserData {
    fn new() -> Self {
        Self(Mutex::new(BackdropRegionDraft::default()))
    }
}

#[derive(Debug)]
pub struct AfarBackdropSurfaceUserData {
    surface: Mutex<Weak<WlSurface>>,
}

impl AfarBackdropSurfaceUserData {
    fn new(surface: WlSurface) -> Self {
        Self {
            surface: Mutex::new(surface.downgrade()),
        }
    }

    fn wl_surface(&self) -> Option<WlSurface> {
        self.surface.lock().unwrap().upgrade().ok()
    }
}

#[derive(Debug, Default)]
struct AttachedBackdropSurface(Mutex<Option<ObjectId>>);

#[derive(Debug, Clone)]
pub struct AfarBackdropGlobalData {
    managers: Arc<Mutex<Vec<Weak<AfarBackdropManagerV1>>>>,
}

#[derive(Debug)]
pub(super) struct AfarBackdropState {
    _global: GlobalId,
    managers: Arc<Mutex<Vec<Weak<AfarBackdropManagerV1>>>>,
}

impl AfarBackdropState {
    pub(super) fn new(display: &DisplayHandle) -> Self {
        let managers = Arc::new(Mutex::new(Vec::new()));
        let global = display.create_global::<State, AfarBackdropManagerV1, _>(
            1,
            AfarBackdropGlobalData {
                managers: managers.clone(),
            },
        );
        Self {
            _global: global,
            managers,
        }
    }

    pub(super) fn send_capabilities(&self, capabilities: manager::Capability) {
        self.managers.lock().unwrap().retain(|manager| {
            let Ok(manager) = manager.upgrade() else {
                return false;
            };
            manager.capabilities(capabilities);
            true
        });
    }
}

fn current_capabilities(state: &State) -> manager::Capability {
    if state
        .background
        .as_ref()
        .is_some_and(super::Background::available)
    {
        full_capabilities()
    } else {
        manager::Capability::empty()
    }
}

fn detach_surface_backdrop(surface: &WlSurface, resource_id: &ObjectId) {
    compositor::with_states(surface, |states| {
        if let Some(attached) = states.data_map.get::<AttachedBackdropSurface>() {
            let mut slot = attached.0.lock().unwrap();
            if slot.as_ref() == Some(resource_id) {
                *slot = None;
                let mut cached = states
                    .cached_state
                    .get::<AfarBackdropSurfaceCachedState>();
                let pending = cached.pending();
                pending.regions.clear();
                pending.dirty = true;
            }
        }
    });
}

impl GlobalDispatch<AfarBackdropManagerV1, AfarBackdropGlobalData> for State {
    fn bind(
        state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<AfarBackdropManagerV1>,
        global_data: &AfarBackdropGlobalData,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let manager = data_init.init(resource, ());
        manager.capabilities(current_capabilities(state));
        global_data.managers.lock().unwrap().push(manager.downgrade());
    }
}

impl Dispatch<AfarBackdropManagerV1, ()> for State {
    fn request(
        _state: &mut Self,
        _client: &Client,
        resource: &AfarBackdropManagerV1,
        request: manager::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            manager::Request::GetBackdrop { id, surface } => {
                let already_attached = compositor::with_states(&surface, |states| {
                    let attached = states
                        .data_map
                        .get_or_insert(AttachedBackdropSurface::default);
                    attached.0.lock().unwrap().is_some()
                });
                let ctrl = data_init.init(id, AfarBackdropSurfaceUserData::new(surface.clone()));
                if already_attached {
                    resource.post_error(
                        manager::Error::BackdropExists,
                        "wl_surface already has an active afar_backdrop_surface_v1",
                    );
                    return;
                }
                compositor::with_states(&surface, |states| {
                    let attached = states
                        .data_map
                        .get_or_insert(AttachedBackdropSurface::default);
                    *attached.0.lock().unwrap() = Some(ctrl.id());
                });
            }
            manager::Request::CreateRegion { id } => {
                data_init.init(id, AfarBackdropRegionUserData::new());
            }
            manager::Request::Destroy => {}
            _ => {}
        }
    }
}

fn valid_unit(v: f64) -> bool {
    v.is_finite() && (0.0..=1.0).contains(&v)
}

fn valid_non_negative(v: f64) -> bool {
    v.is_finite() && v >= 0.0
}

impl Dispatch<AfarBackdropRegionV1, AfarBackdropRegionUserData> for State {
    fn request(
        _state: &mut Self,
        _client: &Client,
        resource: &AfarBackdropRegionV1,
        request: region::Request,
        data: &AfarBackdropRegionUserData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let mut draft = data.0.lock().unwrap();
        match request {
            region::Request::SetRect {
                x,
                y,
                width,
                height,
            } => {
                if !x.is_finite()
                    || !y.is_finite()
                    || !width.is_finite()
                    || !height.is_finite()
                    || width <= 0.0
                    || height <= 0.0
                {
                    resource.post_error(
                        region::Error::InvalidValue,
                        "backdrop rect width and height must be strictly positive",
                    );
                    return;
                }
                draft.rect = Some(Rectangle::new((x, y).into(), (width, height).into()));
            }
            region::Request::SetCornerRadius {
                top_left,
                top_right,
                bottom_right,
                bottom_left,
            } => {
                if !valid_non_negative(top_left)
                    || !valid_non_negative(top_right)
                    || !valid_non_negative(bottom_right)
                    || !valid_non_negative(bottom_left)
                {
                    resource.post_error(
                        region::Error::InvalidValue,
                        "backdrop corner radii must be non-negative",
                    );
                    return;
                }
                draft.material.corner_radii = [
                    top_left as f32,
                    top_right as f32,
                    bottom_right as f32,
                    bottom_left as f32,
                ];
            }
            region::Request::SetCornerExponent { exponent } => {
                if !exponent.is_finite() || exponent < 2.0 {
                    resource.post_error(
                        region::Error::InvalidValue,
                        "backdrop corner exponent must be at least 2.0",
                    );
                    return;
                }
                draft.material.corner_exponent = exponent.min(MAX_CORNER_EXPONENT) as f32;
            }
            region::Request::SetBlur {
                radius,
                frost,
                edge_frost,
            } => {
                if !valid_non_negative(radius) || !valid_unit(frost) || !valid_unit(edge_frost) {
                    resource.post_error(
                        region::Error::InvalidValue,
                        "backdrop blur radius must be >= 0 and frost/edge_frost in [0, 1]",
                    );
                    return;
                }
                draft.material.blur_radius = radius.min(MAX_BLUR_RADIUS) as f32;
                draft.material.frost = frost as f32;
                draft.material.edge_frost = edge_frost as f32;
            }
            region::Request::SetRefraction {
                bevel_width,
                strength,
                profile,
                power,
            } => {
                let profile = match profile {
                    WEnum::Value(region::BevelProfile::Smooth) => BevelProfile::Smooth,
                    WEnum::Value(region::BevelProfile::Spherical) => BevelProfile::Spherical,
                    WEnum::Value(region::BevelProfile::Dome) => BevelProfile::Dome,
                    WEnum::Value(_) | WEnum::Unknown(_) => {
                        resource.post_error(
                            region::Error::InvalidEnum,
                            "unknown backdrop bevel_profile enum value",
                        );
                        return;
                    }
                };
                if !valid_non_negative(bevel_width)
                    || !strength.is_finite()
                    || !power.is_finite()
                    || power <= 0.0
                {
                    resource.post_error(
                        region::Error::InvalidValue,
                        "backdrop bevel_width must be >= 0 and power > 0",
                    );
                    return;
                }
                draft.material.bevel_width = bevel_width.min(MAX_BEVEL_WIDTH) as f32;
                draft.material.refraction = strength.clamp(-MAX_REFRACTION, MAX_REFRACTION) as f32;
                draft.material.bevel_profile = profile;
                draft.material.bevel_power = power.clamp(0.25, 4.0) as f32;
            }
            region::Request::SetDispersion { strength } => {
                if !valid_non_negative(strength) {
                    resource.post_error(
                        region::Error::InvalidValue,
                        "backdrop dispersion strength must be non-negative",
                    );
                    return;
                }
                draft.material.dispersion = strength.min(MAX_DISPERSION) as f32;
            }
            region::Request::SetColorAdjust {
                saturation,
                brightness,
                contrast,
            } => {
                if !valid_non_negative(saturation)
                    || !brightness.is_finite()
                    || !(-1.0..=1.0).contains(&brightness)
                    || !valid_non_negative(contrast)
                {
                    resource.post_error(
                        region::Error::InvalidValue,
                        "backdrop saturation/contrast must be >= 0 and brightness in [-1, 1]",
                    );
                    return;
                }
                draft.material.saturation = saturation.min(MAX_COLOR_SCALE) as f32;
                draft.material.brightness = brightness as f32;
                draft.material.contrast = contrast.min(MAX_COLOR_SCALE) as f32;
            }
            region::Request::SetTint {
                red,
                green,
                blue,
                alpha,
            } => {
                if !valid_unit(red) || !valid_unit(green) || !valid_unit(blue) || !valid_unit(alpha)
                {
                    resource.post_error(
                        region::Error::InvalidValue,
                        "backdrop tint RGBA channels must be in [0, 1]",
                    );
                    return;
                }
                draft.material.tint = [red as f32, green as f32, blue as f32, alpha as f32];
            }
            region::Request::SetSpecular {
                top_sheen,
                bottom_caustic,
                rim_width,
                light_angle,
            } => {
                if !valid_unit(top_sheen)
                    || !valid_unit(bottom_caustic)
                    || !valid_non_negative(rim_width)
                    || !light_angle.is_finite()
                {
                    resource.post_error(
                        region::Error::InvalidValue,
                        "backdrop specular intensities must be in [0, 1] and rim_width >= 0",
                    );
                    return;
                }
                draft.material.top_sheen = top_sheen as f32;
                draft.material.bottom_caustic = bottom_caustic as f32;
                draft.material.rim_width = rim_width.min(MAX_RIM_WIDTH) as f32;
                draft.material.light_angle_deg = light_angle.rem_euclid(360.0) as f32;
            }
            region::Request::SetNoise { strength } => {
                if !strength.is_finite() || !(0.0..=MAX_NOISE).contains(&strength) {
                    resource.post_error(
                        region::Error::InvalidValue,
                        "backdrop noise strength must be in [0, 0.25]",
                    );
                    return;
                }
                draft.material.noise = strength as f32;
            }
            region::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<AfarBackdropSurfaceV1, AfarBackdropSurfaceUserData> for State {
    fn request(
        _state: &mut Self,
        _client: &Client,
        resource: &AfarBackdropSurfaceV1,
        request: surface_ctrl::Request,
        data: &AfarBackdropSurfaceUserData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let Some(surface) = data.wl_surface() else {
            return;
        };
        match request {
            surface_ctrl::Request::Clear => {
                compositor::with_states(&surface, |states| {
                    let mut cached = states
                        .cached_state
                        .get::<AfarBackdropSurfaceCachedState>();
                    let pending = cached.pending();
                    pending.regions.clear();
                    pending.dirty = true;
                });
            }
            surface_ctrl::Request::AddRegion { region } => {
                let Some(region_data) = region.data::<AfarBackdropRegionUserData>() else {
                    return;
                };
                let snapshot = {
                    let draft = region_data.0.lock().unwrap();
                    let Some(rect) = draft.rect else {
                        resource.post_error(
                            surface_ctrl::Error::InvalidRegion,
                            "afar_backdrop_region_v1 has no rect configured via set_rect",
                        );
                        return;
                    };
                    BackdropRegionSpec {
                        rect,
                        material: draft.material,
                    }
                };
                let mut overflow = false;
                compositor::with_states(&surface, |states| {
                    let mut cached = states
                        .cached_state
                        .get::<AfarBackdropSurfaceCachedState>();
                    let pending = cached.pending();
                    if !pending.dirty {
                        pending.regions.clear();
                        pending.dirty = true;
                    }
                    if pending.regions.len() >= MAX_BACKDROP_REGIONS {
                        overflow = true;
                    } else {
                        pending.regions.push(snapshot);
                    }
                });
                if overflow {
                    resource.post_error(
                        surface_ctrl::Error::TooManyRegions,
                        "exceeded maximum backdrop regions per surface (32)",
                    );
                }
            }
            surface_ctrl::Request::Destroy => {
                detach_surface_backdrop(&surface, &resource.id());
            }
            _ => {}
        }
    }

    fn destroyed(
        _state: &mut Self,
        _client: ClientId,
        resource: &AfarBackdropSurfaceV1,
        data: &AfarBackdropSurfaceUserData,
    ) {
        if let Some(surface) = data.wl_surface() {
            detach_surface_backdrop(&surface, &resource.id());
        }
    }
}
