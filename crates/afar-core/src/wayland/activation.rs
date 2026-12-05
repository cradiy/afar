use std::time::{Duration, Instant};

use smithay::{
    input::Seat,
    reexports::wayland_server::{DisplayHandle, backend::ClientId},
    utils::Serial,
    wayland::xdg_activation::{
        XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
    },
};

use super::{
    ClientState, InputActivity, Resource, SpaceId, State, WaylandServer, WindowId, WlSurface,
    scene::SceneOwner,
};

const INPUT_LIFETIME: Duration = Duration::from_secs(10);
const MAX_TOKENS: usize = 128;

struct Grant {
    deadline: Instant,
    agent_space: Option<SpaceId>,
}

struct Pending {
    target: WindowId,
    deadline: Instant,
}

pub(super) struct Activation {
    state: XdgActivationState,
    // Only the latest valid request can own the next focus transition.
    pending: Option<Pending>,
}

impl Activation {
    pub fn new(display: &DisplayHandle) -> Self {
        Self {
            state: XdgActivationState::new::<State>(display),
            pending: None,
        }
    }

    pub fn clear(&mut self) {
        self.state.retain_tokens(|_, _| false);
        self.pending = None;
    }

    pub fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub fn forget_target(&mut self, target: &WindowId) {
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| &pending.target == target)
        {
            self.pending = None;
        }
    }
}

impl WaylandServer {
    /// Takes the latest authorized native activation once its captured role is
    /// mapped and placed. Window interactions, exclusive layer focus and grabs
    /// defer the handoff.
    /// The owner applies the returned target through its shared focus command.
    pub fn take_activation_request(&mut self) -> Option<WindowId> {
        let pending = self.state.activation.pending.as_ref()?;
        let window = self.window(&pending.target);
        if pending.deadline <= Instant::now()
            || self.state.input_activity != InputActivity::Enabled
            || self.state.outputs.is_empty()
            || window.is_none()
        {
            self.state.activation.pending = None;
            return None;
        }
        let window = window.unwrap();
        if !window.is_mapped()
            || window.location().is_none()
            || self.state.exclusive_layer().is_some()
            || self.focus_change_busy()
        {
            return None;
        }
        Some(self.state.activation.pending.take().unwrap().target)
    }

    /// Takes the latest authorized activation queued for a mapped, placed window
    /// inside an Agent Space.
    pub fn take_agent_activation_request(&mut self, space: SpaceId) -> Option<WindowId> {
        let runtime = self.state.agent_spaces.runtimes.get(&space)?;
        let (target, deadline) = runtime.pending_activation.clone()?;
        let window = self.window(&target);
        if deadline <= Instant::now()
            || self.session_locked()
            || window.is_none_or(|w| w.space() != space)
        {
            if let Some(runtime) = self.state.agent_spaces.runtimes.get_mut(&space) {
                runtime.pending_activation = None;
            }
            return None;
        }
        let window = window.unwrap();
        if !window.is_mapped() || window.location().is_none() || self.state.agent_window_geometry_busy(&target) {
            return None;
        }
        if let Some(runtime) = self.state.agent_spaces.runtimes.get_mut(&space) {
            runtime.pending_activation = None;
        }
        Some(target)
    }
}

impl State {
    pub(super) fn queue_x11_activation(&mut self, target: WindowId) {
        if self.session_lock.active()
            || self.input_activity != InputActivity::Enabled
            || self.outputs.is_empty()
        {
            return;
        }
        self.activation.pending = Some(Pending {
            target,
            deadline: Instant::now() + INPUT_LIFETIME,
        });
        self.placement_update = true;
    }

    fn layer_activation_input(
        &self,
        client: &ClientId,
        serial: Serial,
        source: Option<&WlSurface>,
    ) -> Option<Instant> {
        let (surface, when) = self.input_serials.pointer_or_touch(serial)?;
        let surface = self.surfaces.get(surface)?;
        if surface.client()?.id() != *client {
            return None;
        }
        let owner = self.surface_owner(surface)?;
        if !matches!(owner, SceneOwner::Layer(_))
            || !self.eligible_scene_owner(&owner)
            || self.surface_outputs(surface).next().is_none()
            || source.is_some_and(|source| {
                !source.is_alive() || self.surface_owner(source).as_ref() != Some(&owner)
            })
        {
            return None;
        }
        Some(when)
    }
}

impl XdgActivationHandler for State {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.activation.state
    }

    fn token_created(&mut self, _: XdgActivationToken, data: XdgActivationTokenData) -> bool {
        if self.session_lock.active() {
            return false;
        }
        let Some((serial, seat)) = &data.serial else {
            return false;
        };
        let Some(seat_handle) = Seat::<Self>::from_resource(seat) else {
            return false;
        };
        let Some(client) = data.client_id.as_ref() else {
            return false;
        };
        let (delivered, agent_space) =
            if let Some(space) = self.agent_spaces.space_for_seat(&seat_handle) {
                let Some(runtime) = self.agent_spaces.runtimes.get(&space) else {
                    return false;
                };
                let Some(delivered) = runtime.keyboard.current_focus().and_then(|focus| {
                    let focused = focus.client()?;
                    if focused.id() != *client || ClientState::space(&focused) != Some(space) {
                        return None;
                    }
                    runtime.input_serials.delivered(*serial, &focus.id())
                }) else {
                    return false;
                };
                (delivered, Some(space))
            } else {
                if self.input_activity != InputActivity::Enabled
                    || self.outputs.is_empty()
                    || seat_handle != self.seat
                {
                    return false;
                }
                let focused_input = self.keyboard.current_focus().and_then(|focus| {
                    let focused = focus.client()?;
                    if focused.id() != *client || focused.get_data::<ClientState>().is_none() {
                        return None;
                    }
                    self.input_serials.delivered(*serial, &focus.id())
                });
                let Some(delivered) = focused_input
                    .or_else(|| self.layer_activation_input(client, *serial, data.surface.as_ref()))
                else {
                    return false;
                };
                (delivered, None)
            };
        let deadline = delivered + INPUT_LIFETIME;
        let now = Instant::now();
        if deadline <= now {
            return false;
        }
        // Reissuing for the same input replaces the previous grant and cannot
        // extend its deadline. Unused grants are bounded independently of the
        // lifetime of the client's activation-token protocol objects.
        self.activation.state.retain_tokens(|_, old| {
            old.user_data.get::<Grant>().unwrap().deadline > now
                && old.serial.as_ref().is_none_or(|(old, _)| old != serial)
        });
        if self.activation.state.tokens().count() >= MAX_TOKENS {
            return false;
        }
        data.user_data.insert_if_missing(|| Grant {
            deadline,
            agent_space,
        });
        true
    }

    fn request_activation(
        &mut self,
        token: XdgActivationToken,
        data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        self.activation.state.remove_token(&token);
        let grant = data
            .user_data
            .get::<Grant>()
            .expect("accepted tokens carry input authority");
        if grant.deadline <= Instant::now() || self.session_lock.active() {
            return;
        }
        if let Some(space) = grant.agent_space {
            let Some(window) = self
                .windows
                .get(&surface.id())
                .filter(|window| window.native().is_some() && window.space == space)
            else {
                return;
            };
            let target = window.id().clone();
            let ready = window.mapped && window.location.is_some();
            if ready {
                self.set_agent_space_focus(space, Some(&target), true);
            } else if let Some(runtime) = self.agent_spaces.runtimes.get_mut(&space) {
                runtime.pending_activation = Some((target, grant.deadline));
                self.placement_update = true;
            }
            return;
        }
        if self.input_activity != InputActivity::Enabled || self.outputs.is_empty() {
            return;
        }
        let Some(window) = self
            .windows
            .get(&surface.id())
            .filter(|window| window.native().is_some() && !self.spaces.is_agent(window.space))
        else {
            return;
        };
        self.activation.pending = Some(Pending {
            target: window.id().clone(),
            deadline: grant.deadline,
        });
        self.placement_update = true;
    }
}
