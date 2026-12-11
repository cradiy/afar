use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use smithay::{
    output::WeakOutput,
    reexports::{
        wayland_protocols::wp::tearing_control::v1::server::{
            wp_tearing_control_manager_v1 as manager, wp_tearing_control_v1 as control,
        },
        wayland_server::{
            Client, DataInit, DisplayHandle, New, WEnum, Weak,
            backend::{ClientId, GlobalId},
        },
    },
    wayland::{
        Dispatch2, GlobalDispatch2,
        compositor::{Cacheable, TraversalAction, with_states, with_surface_tree_downward},
        content_type::ContentTypeSurfaceCachedState,
    },
};

use super::{ContentType, OutputVrr, Resource, State, WaylandServer, WindowMode, WlSurface};

/// Per-surface double-buffered presentation hint from `wp_tearing_control_v1`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum TearingHint {
    #[default]
    Vsync,
    Async,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct TearingCachedState {
    hint: TearingHint,
}

impl Cacheable for TearingCachedState {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        *self
    }

    fn merge_into(self, into: &mut Self, _dh: &DisplayHandle) {
        *into = self;
    }
}

struct SurfaceTearingActive(AtomicBool);

#[derive(Default)]
pub(super) struct TearingControl {
    global: Option<GlobalId>,
}

pub(super) struct Manager;

pub(super) struct Control {
    surface: Weak<WlSurface>,
    active: Arc<SurfaceTearingActive>,
}

fn surface_active_flag(surface: &WlSurface) -> Arc<SurfaceTearingActive> {
    with_states(surface, |states| {
        states
            .data_map
            .insert_if_missing_threadsafe(|| Arc::new(SurfaceTearingActive(AtomicBool::new(false))));
        Arc::clone(
            states
                .data_map
                .get::<Arc<SurfaceTearingActive>>()
                .expect("inserted surface tearing active flag"),
        )
    })
}

fn set_pending_hint(surface: &WlSurface, hint: TearingHint) {
    with_states(surface, |states| {
        states
            .cached_state
            .get::<TearingCachedState>()
            .pending()
            .hint = hint;
    });
}

pub(super) fn surface_tearing_hint(surface: &WlSurface) -> TearingHint {
    with_states(surface, |states| {
        if !states.cached_state.has::<TearingCachedState>() {
            return TearingHint::Vsync;
        }
        states
            .cached_state
            .get::<TearingCachedState>()
            .current()
            .hint
    })
}

impl GlobalDispatch2<manager::WpTearingControlManagerV1, State> for Manager {
    fn bind(
        &self,
        _state: &mut State,
        _display: &DisplayHandle,
        _client: &Client,
        resource: New<manager::WpTearingControlManagerV1>,
        data_init: &mut DataInit<'_, State>,
    ) {
        data_init.init(resource, Manager);
    }
}

impl Dispatch2<manager::WpTearingControlManagerV1, State> for Manager {
    fn request(
        &self,
        _state: &mut State,
        _client: &Client,
        resource: &manager::WpTearingControlManagerV1,
        request: manager::Request,
        _display: &DisplayHandle,
        data_init: &mut DataInit<'_, State>,
    ) {
        match request {
            manager::Request::Destroy => {}
            manager::Request::GetTearingControl { id, surface } => {
                let active = surface_active_flag(&surface);
                if active.0.swap(true, Ordering::AcqRel) {
                    resource.post_error(
                        manager::Error::TearingControlExists,
                        "wl_surface already has a wp_tearing_control_v1 object",
                    );
                    return;
                }
                data_init.init(
                    id,
                    Control {
                        surface: surface.downgrade(),
                        active,
                    },
                );
            }
            _ => {}
        }
    }
}

impl Dispatch2<control::WpTearingControlV1, State> for Control {
    fn request(
        &self,
        _state: &mut State,
        _client: &Client,
        _resource: &control::WpTearingControlV1,
        request: control::Request,
        _display: &DisplayHandle,
        _data_init: &mut DataInit<'_, State>,
    ) {
        match request {
            control::Request::SetPresentationHint { hint } => {
                let Ok(surface) = self.surface.upgrade() else {
                    return;
                };
                let parsed = match hint {
                    WEnum::Value(control::PresentationHint::Vsync) => TearingHint::Vsync,
                    WEnum::Value(control::PresentationHint::Async) => TearingHint::Async,
                    _ => return,
                };
                set_pending_hint(&surface, parsed);
            }
            control::Request::Destroy => {
                self.release();
            }
            _ => {}
        }
    }

    fn destroyed(
        &self,
        _state: &mut State,
        _client: ClientId,
        _resource: &control::WpTearingControlV1,
    ) {
        self.release();
    }
}

impl Control {
    fn release(&self) {
        if self.active.0.swap(false, Ordering::AcqRel)
            && let Ok(surface) = self.surface.upgrade()
        {
            // Spec: destroying the tearing control reverts the presentation hint to vsync
            // on the next wl_surface.commit.
            set_pending_hint(&surface, TearingHint::Vsync);
        }
    }
}

impl WaylandServer {
    /// Advertise standard `wp_tearing_control_manager_v1` v1 only when the
    /// active display backend supports asynchronous (tearing) page flips.
    pub fn enable_tearing_control(&mut self) {
        if self.state.tearing_control.global.is_some() {
            return;
        }
        self.state.tearing_control.global = Some(
            self.display
                .handle()
                .create_global::<State, manager::WpTearingControlManagerV1, _>(1, Manager),
        );
    }

    /// Withdraw `wp_tearing_control_manager_v1` when a replacement backend does
    /// not support asynchronous page flips.
    pub fn disable_tearing_control(&mut self) {
        if let Some(global) = self.state.tearing_control.global.take() {
            self.display.handle().remove_global::<State>(global);
        }
    }

    /// Effective variable refresh rate policy for `identity` (runtime
    /// `zwlr_output_management_v1` override takes precedence over KDL config).
    pub fn output_vrr_policy(&self, identity: &WeakOutput) -> OutputVrr {
        self.state
            .outputs
            .get(identity)
            .and_then(|output| output.runtime_vrr.or(output.config.vrr))
            .unwrap_or_default()
    }

    /// Whether a foreground fullscreen window currently occupies `identity`
    /// while the session is unlocked.
    pub fn output_has_foreground_fullscreen(&self, identity: &WeakOutput) -> bool {
        if self.state.session_lock.active() {
            return false;
        }
        self.state
            .outputs
            .get(identity)
            .is_some_and(|output| self.state.foreground_fullscreen(&output.output))
    }

    /// Whether `identity` allows tearing and its topmost visible window is a
    /// fullscreen surface whose committed presentation hint is `async`.
    pub fn output_wants_tearing(&self, identity: &WeakOutput) -> bool {
        if self.state.session_lock.active() {
            return false;
        }
        let Some(output) = self.state.outputs.get(identity) else {
            return false;
        };
        if !output.config.allow_tearing.unwrap_or(true) {
            return false;
        }
        let Some(window) = self
            .state
            .stacking
            .iter()
            .rev()
            .map(|id| &self.state.windows[&id.surface])
            .find(|window| {
                window.output.as_ref() == Some(&output.output)
                    && !window.is_minimized()
                    && self.state.window_space_visible(window, Some(identity))
            })
        else {
            return false;
        };
        window.mode() == WindowMode::Fullscreen
            && window.output.as_ref() == Some(&output.output)
            && surface_tearing_hint(window.surface()) == TearingHint::Async
    }

    /// Effective `wp_content_type_v1` hint for `identity`, derived from its
    /// foreground fullscreen window's surface tree (root surface first, then
    /// committed subsurfaces such as hardware video layers). Returns `None`
    /// while locked or when no foreground fullscreen window occupies `identity`.
    pub fn output_content_type(&self, identity: &WeakOutput) -> ContentType {
        if self.state.session_lock.active() {
            return ContentType::None;
        }
        let Some(output) = self.state.outputs.get(identity) else {
            return ContentType::None;
        };
        let Some(window) = self
            .state
            .stacking
            .iter()
            .rev()
            .map(|id| &self.state.windows[&id.surface])
            .find(|window| {
                window.output.as_ref() == Some(&output.output)
                    && !window.is_minimized()
                    && self.state.window_space_visible(window, Some(identity))
            })
        else {
            return ContentType::None;
        };
        if window.mode() != WindowMode::Fullscreen || window.output.as_ref() != Some(&output.output)
        {
            return ContentType::None;
        }
        surface_tree_content_type(window.surface())
    }
}

fn surface_tree_content_type(root: &WlSurface) -> ContentType {
    let mut resolved = ContentType::None;
    with_surface_tree_downward(
        root,
        (),
        |_, states, ()| {
            if resolved != ContentType::None {
                return TraversalAction::SkipChildren;
            }
            if states.cached_state.has::<ContentTypeSurfaceCachedState>() {
                let current = *states
                    .cached_state
                    .get::<ContentTypeSurfaceCachedState>()
                    .current()
                    .content_type();
                if current != ContentType::None {
                    resolved = current;
                    return TraversalAction::SkipChildren;
                }
            }
            TraversalAction::DoChildren(())
        },
        |_, _, ()| {},
        |_, _, ()| true,
    );
    resolved
}
