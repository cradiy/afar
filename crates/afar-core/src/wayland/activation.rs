use std::time::{Duration, Instant};

use smithay::{
    input::Seat,
    reexports::wayland_server::DisplayHandle,
    wayland::xdg_activation::{
        XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
    },
};

use super::{ClientState, InputActivity, Resource, State, WaylandServer, WindowId, WlSurface};

const INPUT_LIFETIME: Duration = Duration::from_secs(10);
const MAX_TOKENS: usize = 128;

struct Grant {
    deadline: Instant,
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
    /// mapped and placed. Pointer, popup and touch grabs defer it until release.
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
            || self.pointer_grabbed()
            || self.touch_grabbed()
        {
            return None;
        }
        Some(self.state.activation.pending.take().unwrap().target)
    }
}

impl XdgActivationHandler for State {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.activation.state
    }

    fn token_created(&mut self, _: XdgActivationToken, data: XdgActivationTokenData) -> bool {
        if self.session_lock.active()
            || self.input_activity != InputActivity::Enabled
            || self.outputs.is_empty()
        {
            return false;
        }
        let Some((serial, seat)) = &data.serial else {
            return false;
        };
        if Seat::<Self>::from_resource(seat).as_ref() != Some(&self.seat) {
            return false;
        }
        let Some(focus) = self.keyboard.current_focus() else {
            return false;
        };
        let Some(client) = focus.client() else {
            return false;
        };
        if client.get_data::<ClientState>().is_none()
            || data.client_id.as_ref() != Some(&client.id())
        {
            return false;
        }
        let Some(delivered) = self.input_serials.delivered(*serial, &focus.id()) else {
            return false;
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
        data.user_data.insert_if_missing(|| Grant { deadline });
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
        if grant.deadline <= Instant::now()
            || self.input_activity != InputActivity::Enabled
            || self.outputs.is_empty()
        {
            return;
        }
        let Some(window) = self
            .windows
            .get(&surface.id())
            .filter(|window| window.native().is_some())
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
