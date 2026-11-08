use smithay::{
    input::Seat,
    reexports::wayland_server::DisplayHandle,
    utils::Serial,
    wayland::selection::{
        SelectionHandler,
        data_device::{DataDeviceHandler, DataDeviceState, set_data_device_focus},
        primary_selection::{PrimarySelectionHandler, PrimarySelectionState, set_primary_focus},
    },
};

use super::{InputActivity, ObjectId, Resource, State, WlSurface};

mod drag;

pub(super) struct DataDevice {
    state: DataDeviceState,
    primary: PrimarySelectionState,
    display: DisplayHandle,
    // Latest delivered press/release for keyboard and pointer. Focus changes
    // discard other clients' authority; same-client popup transitions preserve it.
    serials: [Option<(Serial, ObjectId)>; 4],
    pub drag: Option<drag::Drag>,
    pub cancel_key: bool,
    next_drag: u64,
}

impl DataDevice {
    pub fn new(display: &DisplayHandle) -> Self {
        Self {
            state: DataDeviceState::new::<State>(display),
            primary: PrimarySelectionState::new_with_filter::<State, _>(display, |client| {
                client.get_data::<super::ClientState>().is_some()
            }),
            display: display.clone(),
            serials: std::array::from_fn(|_| None),
            drag: None,
            cancel_key: false,
            next_drag: 0,
        }
    }

    pub fn input(&mut self, index: usize, serial: Serial, surface: ObjectId) {
        self.serials[index] = Some((serial, surface));
    }
}

impl State {
    pub(super) fn selection_focus(&mut self, seat: &Seat<Self>, surface: Option<&WlSurface>) {
        for record in &mut self.data_device.serials {
            if record.as_ref().is_some_and(|(_, old)| {
                surface.is_none_or(|surface| !surface.id().same_client_as(old))
            }) {
                *record = None;
            }
        }
        let client = surface.and_then(Resource::client);
        set_data_device_focus::<Self>(&self.data_device.display, seat, client.clone());
        set_primary_focus::<Self>(&self.data_device.display, seat, client);
    }
}

impl SelectionHandler for State {
    type SelectionUserData = ();
}

impl DataDeviceHandler for State {
    fn data_device_state(&mut self) -> &mut DataDeviceState {
        &mut self.data_device.state
    }

    fn allow_dnd(&mut self, seat: &Seat<Self>, origin: &WlSurface, _: Serial) -> bool {
        seat == &self.seat
            && origin
                .client()
                .is_some_and(|client| client.get_data::<super::ClientState>().is_some())
            && self.input_activity == InputActivity::Enabled
            && self.pointer_present
            && self.output.is_some()
            && self.interaction.is_none()
            && self.data_device.drag.is_none()
            && self.pointer.grab_start_data().is_some_and(|start| {
                start
                    .focus
                    .as_ref()
                    .is_some_and(|(surface, _)| surface == origin)
            })
            && self.surface_origin(origin).is_some()
    }

    fn allow_selection(&mut self, seat: &Seat<Self>, serial: Serial) -> bool {
        if seat != &self.seat || self.input_activity != InputActivity::Enabled {
            return false;
        }
        let Some(focus) = self.keyboard.current_focus().filter(|surface| {
            surface
                .client()
                .is_some_and(|client| client.get_data::<super::ClientState>().is_some())
        }) else {
            return false;
        };
        self.keyboard.last_enter() == Some(serial)
            || (self
                .pointer
                .current_focus()
                .is_some_and(|surface| surface.id().same_client_as(&focus.id()))
                && self.pointer.last_enter() == Some(serial)
                && self
                    .keyboard
                    .last_enter()
                    .is_some_and(|enter| serial >= enter))
            || self
                .data_device
                .serials
                .iter()
                .flatten()
                .any(|(sent, surface)| *sent == serial && surface.same_client_as(&focus.id()))
    }
}

impl PrimarySelectionHandler for State {
    fn primary_selection_state(&mut self) -> &mut PrimarySelectionState {
        &mut self.data_device.primary
    }

    fn allow_selection(&mut self, seat: &Seat<Self>, serial: Serial) -> bool {
        DataDeviceHandler::allow_selection(self, seat, serial)
    }
}
