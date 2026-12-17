use std::{collections::HashMap, sync::Mutex};

use smithay::{
    output::{Output, WeakOutput},
    reexports::{
        wayland_protocols::wp::color_management::v1::server::{
            wp_color_management_output_v1::{self as cm_output, WpColorManagementOutputV1},
            wp_color_management_surface_feedback_v1::{
                self as cm_feedback, WpColorManagementSurfaceFeedbackV1,
            },
            wp_color_management_surface_v1::{self as cm_surface, WpColorManagementSurfaceV1},
            wp_color_manager_v1::{self as manager, WpColorManagerV1},
            wp_image_description_creator_icc_v1::{self as icc_creator, WpImageDescriptionCreatorIccV1},
            wp_image_description_creator_params_v1::{
                self as params_creator, WpImageDescriptionCreatorParamsV1,
            },
            wp_image_description_info_v1::WpImageDescriptionInfoV1,
            wp_image_description_reference_v1::{
                self as desc_ref, WpImageDescriptionReferenceV1,
            },
            wp_image_description_v1::{self as image_desc, WpImageDescriptionV1},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum, Weak,
            backend::{ClientId, GlobalId},
            protocol::wl_surface::WlSurface,
        },
    },
    wayland::compositor::{Cacheable, with_states},
};

use super::State;

const COLOR_MANAGER_VERSION: u32 = 2;
const CANONICAL_SRGB_ID: u64 = 1;

// Standard ITU-R BT.709 / IEC 61966-2-1 sRGB CIE 1931 xy chromaticities (* 1_000_000).
const SRGB_RED: (i32, i32) = (640_000, 330_000);
const SRGB_GREEN: (i32, i32) = (300_000, 600_000);
const SRGB_BLUE: (i32, i32) = (150_000, 60_000);
const SRGB_WHITE_D65: (i32, i32) = (312_700, 329_000);

// Default sRGB luminances from wp_color_management_v1:
// min = 0.2 cd/m^2 (* 10_000), max = 80 cd/m^2, reference white = 80 cd/m^2.
const SRGB_MIN_LUM_SCALED: u32 = 2_000;
const SRGB_MAX_LUM: u32 = 80;
const SRGB_REF_LUM: u32 = 80;
const GAMMA22_EEXP: u32 = 22_000;

/// Immutable parametric color space specification for a ready `wp_image_description_v1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ImageDescriptionSpec {
    pub primaries: manager::Primaries,
    pub tf: manager::TransferFunction,
    pub max_cll: Option<u32>,
    pub max_fall: Option<u32>,
}

impl ImageDescriptionSpec {
    pub(crate) const CANONICAL_SRGB: Self = Self {
        primaries: manager::Primaries::Srgb,
        tf: manager::TransferFunction::Gamma22,
        max_cll: None,
        max_fall: None,
    };
}

/// Double-buffered color management state committed on a `wl_surface`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ColorManagementCachedState {
    pub image_description: Option<(ImageDescriptionSpec, manager::RenderIntent)>,
}

impl Cacheable for ColorManagementCachedState {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        *self
    }

    fn merge_into(self, into: &mut Self, _dh: &DisplayHandle) {
        *into = self;
    }
}

#[derive(Default)]
struct ColorManagementSurfaceData {
    resource: Mutex<Option<WpColorManagementSurfaceV1>>,
}

pub(super) struct ColorManagementOutputUserData {
    output: Option<WeakOutput>,
}

pub(super) struct ColorManagementSurfaceUserData {
    surface: Weak<WlSurface>,
}

pub(super) struct ColorManagementFeedbackUserData {
    surface: Weak<WlSurface>,
}

#[derive(Default)]
struct ParametricCreatorInner {
    tf: Option<manager::TransferFunction>,
    primaries: Option<manager::Primaries>,
    max_cll: Option<u32>,
    max_fall: Option<u32>,
}

pub(super) struct ParametricCreatorUserData {
    inner: Mutex<ParametricCreatorInner>,
}

impl Default for ParametricCreatorUserData {
    fn default() -> Self {
        Self {
            inner: Mutex::new(ParametricCreatorInner::default()),
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum ImageDescriptionReadiness {
    Failed,
    Ready {
        spec: ImageDescriptionSpec,
        allow_info: bool,
    },
}

pub(super) struct ImageDescriptionUserData {
    readiness: ImageDescriptionReadiness,
}

impl ImageDescriptionUserData {
    fn failed() -> Self {
        Self {
            readiness: ImageDescriptionReadiness::Failed,
        }
    }

    fn ready(spec: ImageDescriptionSpec, allow_info: bool) -> Self {
        Self {
            readiness: ImageDescriptionReadiness::Ready { spec, allow_info },
        }
    }
}

pub(super) struct ImageDescriptionReferenceUserData {
    spec: ImageDescriptionSpec,
    allow_info: bool,
}

pub(super) struct ColorManagementState {
    _global: GlobalId,
    records: HashMap<ImageDescriptionSpec, u64>,
    next_record_id: u64,
    pending_info: Vec<(WpImageDescriptionInfoV1, ImageDescriptionSpec)>,
}

impl ColorManagementState {
    pub(super) fn new(display: &DisplayHandle) -> Self {
        let mut records = HashMap::new();
        records.insert(ImageDescriptionSpec::CANONICAL_SRGB, CANONICAL_SRGB_ID);
        Self {
            _global: display
                .create_global::<State, WpColorManagerV1, _>(COLOR_MANAGER_VERSION, ()),
            records,
            next_record_id: CANONICAL_SRGB_ID + 1,
            pending_info: Vec::new(),
        }
    }

    fn record_id(&mut self, spec: ImageDescriptionSpec) -> u64 {
        if let Some(&id) = self.records.get(&spec) {
            return id;
        }
        let id = self.next_record_id;
        self.next_record_id = self
            .next_record_id
            .checked_add(1)
            .expect("image description record ids never wrap");
        self.records.insert(spec, id);
        id
    }
}

#[cfg(test)]
pub(crate) fn surface_color_management(surface: &WlSurface) -> ColorManagementCachedState {
    with_states(surface, |states| {
        if !states.cached_state.has::<ColorManagementCachedState>() {
            return ColorManagementCachedState::default();
        }
        *states
            .cached_state
            .get::<ColorManagementCachedState>()
            .current()
    })
}

impl State {
    fn is_live_color_output(&self, identity: &WeakOutput) -> bool {
        self.outputs.get(identity).is_some() || self.agent_spaces.has_live_output(identity)
    }

    /// Emits queued `wp_image_description_info_v1` payloads and their
    /// destructor `done` events after request dispatch completes so newly
    /// created info objects have finished registration in `wayland-backend`.
    pub(super) fn flush_color_management(&mut self) {
        for (info, spec) in self.color_management.pending_info.drain(..) {
            if info.is_alive() {
                emit_image_description_info(&info, spec);
            }
        }
    }
}

fn send_ready(desc: &WpImageDescriptionV1, id: u64) {
    if desc.version() >= 2 {
        desc.ready2((id >> 32) as u32, id as u32);
    } else {
        desc.ready(id as u32);
    }
}

fn emit_image_description_info(info: &WpImageDescriptionInfoV1, spec: ImageDescriptionSpec) {
    info.primaries(
        SRGB_RED.0,
        SRGB_RED.1,
        SRGB_GREEN.0,
        SRGB_GREEN.1,
        SRGB_BLUE.0,
        SRGB_BLUE.1,
        SRGB_WHITE_D65.0,
        SRGB_WHITE_D65.1,
    );
    info.primaries_named(spec.primaries);
    info.tf_named(spec.tf);
    if spec.tf == manager::TransferFunction::Gamma22 {
        info.tf_power(GAMMA22_EEXP);
    }
    info.luminances(SRGB_MIN_LUM_SCALED, SRGB_MAX_LUM, SRGB_REF_LUM);
    info.target_primaries(
        SRGB_RED.0,
        SRGB_RED.1,
        SRGB_GREEN.0,
        SRGB_GREEN.1,
        SRGB_BLUE.0,
        SRGB_BLUE.1,
        SRGB_WHITE_D65.0,
        SRGB_WHITE_D65.1,
    );
    info.target_luminance(SRGB_MIN_LUM_SCALED, SRGB_MAX_LUM);
    if let Some(max_cll) = spec.max_cll {
        info.target_max_cll(max_cll);
    }
    if let Some(max_fall) = spec.max_fall {
        info.target_max_fall(max_fall);
    }
    info.done();
}

fn live_cm_surface(
    data: &ColorManagementSurfaceUserData,
    resource: &WpColorManagementSurfaceV1,
) -> Option<WlSurface> {
    match data.surface.upgrade() {
        Ok(surface) if surface.is_alive() => Some(surface),
        _ => {
            resource.post_error(
                cm_surface::Error::Inert,
                "wl_surface for wp_color_management_surface_v1 has been destroyed",
            );
            None
        }
    }
}

fn detach_cm_surface(data: &ColorManagementSurfaceUserData, resource: &WpColorManagementSurfaceV1) {
    let Ok(surface) = data.surface.upgrade() else {
        return;
    };
    if !surface.is_alive() {
        return;
    }
    with_states(&surface, |states| {
        if let Some(surface_data) = states.data_map.get::<ColorManagementSurfaceData>() {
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
            .get::<ColorManagementCachedState>()
            .pending() = ColorManagementCachedState::default();
    });
}

fn valid_srgb_light_level(value: u32) -> bool {
    u64::from(value) * 10_000 > u64::from(SRGB_MIN_LUM_SCALED) && value <= SRGB_MAX_LUM
}

impl GlobalDispatch<WpColorManagerV1, ()> for State {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<WpColorManagerV1>,
        _: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let manager = data_init.init(resource, ());
        manager.supported_intent(manager::RenderIntent::Perceptual);
        manager.supported_feature(manager::Feature::Parametric);
        manager.supported_tf_named(manager::TransferFunction::Gamma22);
        manager.supported_primaries_named(manager::Primaries::Srgb);
        manager.done();
    }
}

impl Dispatch<WpColorManagerV1, ()> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        manager: &WpColorManagerV1,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            manager::Request::Destroy => {}
            manager::Request::GetOutput { id, output } => {
                let weak = Output::from_resource(&output).map(|output| output.downgrade());
                data_init.init(id, ColorManagementOutputUserData { output: weak });
            }
            manager::Request::GetSurface { id, surface } => {
                let already_exists = with_states(&surface, |states| {
                    states
                        .data_map
                        .insert_if_missing_threadsafe(ColorManagementSurfaceData::default);
                    let data = states
                        .data_map
                        .get::<ColorManagementSurfaceData>()
                        .unwrap();
                    let mut slot = data.resource.lock().unwrap();
                    if slot.as_ref().is_some_and(Resource::is_alive) {
                        true
                    } else {
                        *slot = None;
                        false
                    }
                });
                if already_exists {
                    data_init.init(
                        id,
                        ColorManagementSurfaceUserData {
                            surface: surface.downgrade(),
                        },
                    );
                    manager.post_error(
                        manager::Error::SurfaceExists,
                        "wl_surface already has a wp_color_management_surface_v1 object",
                    );
                    return;
                }
                let resource = data_init.init(
                    id,
                    ColorManagementSurfaceUserData {
                        surface: surface.downgrade(),
                    },
                );
                with_states(&surface, |states| {
                    let data = states
                        .data_map
                        .get::<ColorManagementSurfaceData>()
                        .unwrap();
                    *data.resource.lock().unwrap() = Some(resource);
                });
            }
            manager::Request::GetSurfaceFeedback { id, surface } => {
                data_init.init(
                    id,
                    ColorManagementFeedbackUserData {
                        surface: surface.downgrade(),
                    },
                );
            }
            manager::Request::CreateIccCreator { obj } => {
                data_init.init(obj, ());
                manager.post_error(
                    manager::Error::UnsupportedFeature,
                    "ICC image description creation is not supported",
                );
            }
            manager::Request::CreateParametricCreator { obj } => {
                data_init.init(obj, ParametricCreatorUserData::default());
            }
            manager::Request::CreateWindowsScrgb { image_description } => {
                data_init.init(image_description, ImageDescriptionUserData::failed());
                manager.post_error(
                    manager::Error::UnsupportedFeature,
                    "Windows-scRGB image descriptions are not supported",
                );
            }
            manager::Request::GetImageDescription {
                image_description,
                reference,
            } => {
                let Some(ref_data) = reference.data::<ImageDescriptionReferenceUserData>() else {
                    data_init.init(image_description, ImageDescriptionUserData::failed());
                    return;
                };
                let id = state.color_management.record_id(ref_data.spec);
                let desc = data_init.init(
                    image_description,
                    ImageDescriptionUserData::ready(ref_data.spec, ref_data.allow_info),
                );
                send_ready(&desc, id);
            }
            manager::Request::CreateWindowsBt2100 { image_description } => {
                data_init.init(image_description, ImageDescriptionUserData::failed());
                manager.post_error(
                    manager::Error::UnsupportedFeature,
                    "Windows-BT.2100 image descriptions are not supported",
                );
            }
            _ => {}
        }
    }
}

impl Dispatch<WpColorManagementOutputV1, ColorManagementOutputUserData> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &WpColorManagementOutputV1,
        request: cm_output::Request,
        data: &ColorManagementOutputUserData,
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            cm_output::Request::Destroy => {}
            cm_output::Request::GetImageDescription { image_description } => {
                let live = data
                    .output
                    .as_ref()
                    .is_some_and(|weak| state.is_live_color_output(weak));
                if !live {
                    let desc =
                        data_init.init(image_description, ImageDescriptionUserData::failed());
                    desc.failed(
                        image_desc::Cause::NoOutput,
                        "output no longer exists".into(),
                    );
                    return;
                }
                let desc = data_init.init(
                    image_description,
                    ImageDescriptionUserData::ready(ImageDescriptionSpec::CANONICAL_SRGB, true),
                );
                send_ready(&desc, CANONICAL_SRGB_ID);
            }
            _ => {}
        }
    }
}

impl Dispatch<WpColorManagementSurfaceV1, ColorManagementSurfaceUserData> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        resource: &WpColorManagementSurfaceV1,
        request: cm_surface::Request,
        data: &ColorManagementSurfaceUserData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        match request {
            cm_surface::Request::Destroy => {
                detach_cm_surface(data, resource);
            }
            cm_surface::Request::SetImageDescription {
                image_description,
                render_intent,
            } => {
                let Some(surface) = live_cm_surface(data, resource) else {
                    return;
                };
                let spec = match image_description
                    .data::<ImageDescriptionUserData>()
                    .map(|user| user.readiness)
                {
                    Some(ImageDescriptionReadiness::Ready { spec, .. }) => spec,
                    _ => {
                        resource.post_error(
                            cm_surface::Error::ImageDescription,
                            "image description is not ready",
                        );
                        return;
                    }
                };
                let intent = match render_intent {
                    WEnum::Value(manager::RenderIntent::Perceptual) => {
                        manager::RenderIntent::Perceptual
                    }
                    _ => {
                        resource.post_error(
                            cm_surface::Error::RenderIntent,
                            "unsupported rendering intent",
                        );
                        return;
                    }
                };
                with_states(&surface, |states| {
                    states
                        .cached_state
                        .get::<ColorManagementCachedState>()
                        .pending()
                        .image_description = Some((spec, intent));
                });
            }
            cm_surface::Request::UnsetImageDescription => {
                let Some(surface) = live_cm_surface(data, resource) else {
                    return;
                };
                with_states(&surface, |states| {
                    states
                        .cached_state
                        .get::<ColorManagementCachedState>()
                        .pending()
                        .image_description = None;
                });
            }
            _ => {}
        }
    }

    fn destroyed(
        _: &mut Self,
        _: ClientId,
        resource: &WpColorManagementSurfaceV1,
        data: &ColorManagementSurfaceUserData,
    ) {
        detach_cm_surface(data, resource);
    }
}

impl Dispatch<WpColorManagementSurfaceFeedbackV1, ColorManagementFeedbackUserData> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        resource: &WpColorManagementSurfaceFeedbackV1,
        request: cm_feedback::Request,
        data: &ColorManagementFeedbackUserData,
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            cm_feedback::Request::Destroy => {}
            cm_feedback::Request::GetPreferred { image_description }
            | cm_feedback::Request::GetPreferredParametric { image_description } => {
                let alive = data
                    .surface
                    .upgrade()
                    .is_ok_and(|surface| surface.is_alive());
                if !alive {
                    data_init.init(image_description, ImageDescriptionUserData::failed());
                    resource.post_error(
                        cm_feedback::Error::Inert,
                        "wl_surface for wp_color_management_surface_feedback_v1 has been destroyed",
                    );
                    return;
                }
                let desc = data_init.init(
                    image_description,
                    ImageDescriptionUserData::ready(ImageDescriptionSpec::CANONICAL_SRGB, true),
                );
                send_ready(&desc, CANONICAL_SRGB_ID);
            }
            _ => {}
        }
    }
}

impl Dispatch<WpImageDescriptionCreatorIccV1, ()> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &WpImageDescriptionCreatorIccV1,
        request: icc_creator::Request,
        _: &(),
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let icc_creator::Request::Create { image_description } = request {
            data_init.init(image_description, ImageDescriptionUserData::failed());
        }
    }
}

impl Dispatch<WpImageDescriptionCreatorParamsV1, ParametricCreatorUserData> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        creator: &WpImageDescriptionCreatorParamsV1,
        request: params_creator::Request,
        data: &ParametricCreatorUserData,
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            params_creator::Request::SetTfNamed { tf } => {
                let mut inner = data.inner.lock().unwrap();
                if inner.tf.is_some() {
                    creator.post_error(
                        params_creator::Error::AlreadySet,
                        "transfer function was already set",
                    );
                    return;
                }
                match tf {
                    WEnum::Value(manager::TransferFunction::Gamma22) => {
                        inner.tf = Some(manager::TransferFunction::Gamma22);
                    }
                    _ => {
                        creator.post_error(
                            params_creator::Error::InvalidTf,
                            "unsupported named transfer function",
                        );
                    }
                }
            }
            params_creator::Request::SetTfPower { .. } => {
                creator.post_error(
                    params_creator::Error::UnsupportedFeature,
                    "set_tf_power is not supported",
                );
            }
            params_creator::Request::SetPrimariesNamed { primaries } => {
                let mut inner = data.inner.lock().unwrap();
                if inner.primaries.is_some() {
                    creator.post_error(
                        params_creator::Error::AlreadySet,
                        "primaries were already set",
                    );
                    return;
                }
                match primaries {
                    WEnum::Value(manager::Primaries::Srgb) => {
                        inner.primaries = Some(manager::Primaries::Srgb);
                    }
                    _ => {
                        creator.post_error(
                            params_creator::Error::InvalidPrimariesNamed,
                            "unsupported named primaries",
                        );
                    }
                }
            }
            params_creator::Request::SetPrimaries { .. } => {
                creator.post_error(
                    params_creator::Error::UnsupportedFeature,
                    "set_primaries is not supported",
                );
            }
            params_creator::Request::SetLuminances { .. } => {
                creator.post_error(
                    params_creator::Error::UnsupportedFeature,
                    "set_luminances is not supported",
                );
            }
            params_creator::Request::SetMasteringDisplayPrimaries { .. } => {
                creator.post_error(
                    params_creator::Error::UnsupportedFeature,
                    "set_mastering_display_primaries is not supported",
                );
            }
            params_creator::Request::SetMasteringLuminance { .. } => {
                creator.post_error(
                    params_creator::Error::UnsupportedFeature,
                    "set_mastering_luminance is not supported",
                );
            }
            params_creator::Request::SetMaxCll { max_cll } => {
                data.inner.lock().unwrap().max_cll = Some(max_cll);
            }
            params_creator::Request::SetMaxFall { max_fall } => {
                data.inner.lock().unwrap().max_fall = Some(max_fall);
            }
            params_creator::Request::Create { image_description } => {
                let inner = data.inner.lock().unwrap();
                let (Some(primaries), Some(tf)) = (inner.primaries, inner.tf) else {
                    data_init.init(image_description, ImageDescriptionUserData::failed());
                    creator.post_error(
                        params_creator::Error::IncompleteSet,
                        "both transfer function and primaries must be set before create",
                    );
                    return;
                };
                let max_cll = inner.max_cll;
                let max_fall = inner.max_fall;
                drop(inner);

                if let (Some(cll), Some(fall)) = (max_cll, max_fall)
                    && fall > cll
                {
                    data_init.init(image_description, ImageDescriptionUserData::failed());
                    creator.post_error(
                        params_creator::Error::InvalidLuminance,
                        "max_fall must be less than or equal to max_cll",
                    );
                    return;
                }
                if creator.version() == 1 {
                    if max_cll.is_some_and(|cll| !valid_srgb_light_level(cll))
                        || max_fall.is_some_and(|fall| !valid_srgb_light_level(fall))
                    {
                        data_init.init(image_description, ImageDescriptionUserData::failed());
                        creator.post_error(
                            params_creator::Error::InvalidLuminance,
                            "max_cll and max_fall must lie within mastering luminance range",
                        );
                        return;
                    }
                } else if max_cll.is_some_and(|cll| !valid_srgb_light_level(cll))
                    || max_fall.is_some_and(|fall| !valid_srgb_light_level(fall))
                {
                    let desc =
                        data_init.init(image_description, ImageDescriptionUserData::failed());
                    desc.failed(
                        image_desc::Cause::Unsupported,
                        "content light level outside supported sRGB luminance range".into(),
                    );
                    return;
                }

                let spec = ImageDescriptionSpec {
                    primaries,
                    tf,
                    max_cll,
                    max_fall,
                };
                let id = state.color_management.record_id(spec);
                let desc = data_init.init(
                    image_description,
                    ImageDescriptionUserData::ready(spec, false),
                );
                send_ready(&desc, id);
            }
            _ => {}
        }
    }
}

impl Dispatch<WpImageDescriptionV1, ImageDescriptionUserData> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        resource: &WpImageDescriptionV1,
        request: image_desc::Request,
        data: &ImageDescriptionUserData,
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            image_desc::Request::Destroy => {}
            image_desc::Request::GetInformation { information } => {
                let info = data_init.init(information, ());
                match data.readiness {
                    ImageDescriptionReadiness::Failed => {
                        resource.post_error(
                            image_desc::Error::NotReady,
                            "image description is not ready",
                        );
                    }
                    ImageDescriptionReadiness::Ready {
                        allow_info: false, ..
                    } => {
                        resource.post_error(
                            image_desc::Error::NoInformation,
                            "get_information is not allowed for this image description",
                        );
                    }
                    ImageDescriptionReadiness::Ready {
                        spec,
                        allow_info: true,
                    } => {
                        state.color_management.pending_info.push((info, spec));
                    }
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WpImageDescriptionInfoV1, ()> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &WpImageDescriptionInfoV1,
        _: <WpImageDescriptionInfoV1 as Resource>::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<WpImageDescriptionReferenceV1, ImageDescriptionReferenceUserData> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &WpImageDescriptionReferenceV1,
        request: desc_ref::Request,
        _: &ImageDescriptionReferenceUserData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let desc_ref::Request::Destroy = request {}
    }
}
