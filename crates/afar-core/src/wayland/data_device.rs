use std::{
    io::{self, Write},
    os::fd::OwnedFd,
    sync::Arc,
    time::{Duration, Instant},
};

use smithay::{
    input::Seat,
    reexports::wayland_server::DisplayHandle,
    utils::Serial,
    wayland::selection::{
        SelectionHandler, SelectionSource, SelectionTarget,
        data_device::{
            DataDeviceHandler, DataDeviceState, clear_data_device_selection,
            current_data_device_selection_userdata, request_data_device_client_selection,
            set_data_device_focus, set_data_device_selection,
        },
        ext_data_control::{DataControlHandler, DataControlState},
        primary_selection::{
            PrimarySelectionHandler, PrimarySelectionState, clear_primary_selection,
            current_primary_selection_userdata, request_primary_client_selection, set_primary_focus,
            set_primary_selection,
        },
        wlr_data_control::{
            DataControlHandler as WlrDataControlHandler, DataControlState as WlrDataControlState,
        },
    },
    xwayland::xwm::XwmId,
};

use super::{InputActivity, Resource, State, WlSurface};

mod drag;

pub(super) struct DataDevice {
    state: DataDeviceState,
    primary: PrimarySelectionState,
    control: DataControlState,
    wlr_control: WlrDataControlState,
    pub(super) display: DisplayHandle,
    pub drag: Option<drag::Drag>,
    next_drag: u64,
    pub(super) toplevel_drag: Option<smithay::wayland::xdg_toplevel_drag::XdgToplevelDragManager>,
}

impl DataDevice {
    pub fn new(display: &DisplayHandle) -> Self {
        let primary = PrimarySelectionState::new_with_filter::<State, _>(
            display,
            super::ClientState::is_native,
        );
        let control = DataControlState::new::<State, _>(
            display,
            Some(&primary),
            super::ClientState::is_unrestricted,
        );
        let wlr_control = WlrDataControlState::new::<State, _>(
            display,
            Some(&primary),
            super::ClientState::is_unrestricted,
        );
        Self {
            state: DataDeviceState::new::<State>(display),
            primary,
            control,
            wlr_control,
            display: display.clone(),
            drag: None,
            next_drag: 0,
            toplevel_drag: None,
        }
    }
}

impl State {
    pub(super) fn selection_focus(&mut self, seat: &Seat<Self>, surface: Option<&WlSurface>) {
        self.input_serials.focus(surface);
        let client = surface.and_then(Resource::client);
        set_data_device_focus::<Self>(&self.data_device.display, seat, client.clone());
        set_primary_focus::<Self>(&self.data_device.display, seat, client);
    }
}

const PNG_MIME_TYPE: &str = "image/png";
const CLIPBOARD_WRITE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
pub(super) enum SelectionPayload {
    Png(Arc<[u8]>),
    X11(XwmId),
    AgentClipboard {
        mime_types: Vec<String>,
        bytes: Arc<[u8]>,
    },
}

fn spawn_selection_writer(fd: OwnedFd, bytes: Arc<[u8]>) {
    if let Err(error) = std::thread::Builder::new()
        .name("afar-clipboard".into())
        .spawn(move || write_selection_bytes(fd, &bytes))
    {
        log::warn!("Failed to spawn clipboard writer thread: {error}");
    }
}

impl SelectionHandler for State {
    type SelectionUserData = SelectionPayload;

    fn new_selection(
        &mut self,
        ty: SelectionTarget,
        source: Option<SelectionSource>,
        seat: Seat<Self>,
    ) {
        if seat != self.seat {
            if ty == SelectionTarget::Clipboard {
                self.agent_spaces.set_agent_clipboard_mimes(
                    &seat,
                    source.map_or_else(Vec::new, |source| source.mime_types()),
                );
            }
            return;
        }
        if let Some(xwm) = self.xwm.as_mut() {
            let result = xwm.new_selection(ty, source.map(|source| source.mime_types()));
            self.xwm_result(result);
        }
    }

    fn send_selection(
        &mut self,
        ty: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
        seat: Seat<Self>,
        user_data: &Self::SelectionUserData,
    ) {
        if let SelectionPayload::AgentClipboard { mime_types, bytes } = user_data {
            if seat != self.seat
                && ty == SelectionTarget::Clipboard
                && mime_types.contains(&mime_type)
            {
                spawn_selection_writer(fd, Arc::clone(bytes));
            }
            return;
        }
        if seat != self.seat {
            return;
        }
        match user_data {
            SelectionPayload::Png(bytes) => {
                if ty == SelectionTarget::Clipboard && mime_type == PNG_MIME_TYPE {
                    spawn_selection_writer(fd, Arc::clone(bytes));
                }
            }
            SelectionPayload::X11(xwm_id) => {
                if let Some(xwm) = self.xwm.as_mut().filter(|current| current.id() == *xwm_id)
                    && let Err(error) = xwm.send_selection(ty, mime_type, fd)
                {
                    log::debug!("Failed to fulfill Wayland request from X11 selection: {error}");
                }
            }
            SelectionPayload::AgentClipboard { .. } => unreachable!(),
        }
    }
}

impl State {
    pub(super) fn send_selection_to_x11(
        &mut self,
        selection: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
    ) {
        match selection {
            SelectionTarget::Clipboard => {
                let server_payload =
                    current_data_device_selection_userdata::<Self>(&self.seat).map(|data| data.clone());
                match server_payload {
                    Some(SelectionPayload::Png(bytes)) => {
                        if mime_type == PNG_MIME_TYPE {
                            spawn_selection_writer(fd, bytes);
                        }
                        return;
                    }
                    Some(SelectionPayload::X11(_)) | Some(SelectionPayload::AgentClipboard { .. }) => {
                        return;
                    }
                    None => {}
                }
                if let Err(error) =
                    request_data_device_client_selection::<Self>(&self.seat, mime_type, fd)
                {
                    log::debug!("Failed to fulfill X11 clipboard request: {error}");
                }
            }
            SelectionTarget::Primary => {
                let has_server_payload =
                    current_primary_selection_userdata::<Self>(&self.seat).is_some();
                if has_server_payload {
                    return;
                }
                if let Err(error) =
                    request_primary_client_selection::<Self>(&self.seat, mime_type, fd)
                {
                    log::debug!("Failed to fulfill X11 primary selection request: {error}");
                }
            }
        }
    }

    pub(super) fn set_x11_selection(
        &mut self,
        xwm: XwmId,
        selection: SelectionTarget,
        mime_types: Vec<String>,
    ) {
        match selection {
            SelectionTarget::Clipboard => set_data_device_selection::<Self>(
                &self.data_device.display,
                &self.seat,
                mime_types,
                SelectionPayload::X11(xwm),
            ),
            SelectionTarget::Primary => set_primary_selection::<Self>(
                &self.data_device.display,
                &self.seat,
                mime_types,
                SelectionPayload::X11(xwm),
            ),
        }
    }

    pub(super) fn clear_x11_selection(
        &mut self,
        xwm: Option<XwmId>,
        selection: SelectionTarget,
    ) {
        let matches_owner = |payload: &SelectionPayload| {
            matches!(payload, SelectionPayload::X11(owner) if xwm.is_none_or(|expected| *owner == expected))
        };
        match selection {
            SelectionTarget::Clipboard => {
                let owned = current_data_device_selection_userdata::<Self>(&self.seat)
                    .is_some_and(|payload| matches_owner(&payload));
                if owned {
                    clear_data_device_selection::<Self>(&self.data_device.display, &self.seat);
                }
            }
            SelectionTarget::Primary => {
                let owned = current_primary_selection_userdata::<Self>(&self.seat)
                    .is_some_and(|payload| matches_owner(&payload));
                if owned {
                    clear_primary_selection::<Self>(&self.data_device.display, &self.seat);
                }
            }
        }
    }

    pub(super) fn sync_compositor_selection_to_xwm(&mut self) {
        let has_png = current_data_device_selection_userdata::<Self>(&self.seat)
            .is_some_and(|payload| matches!(&*payload, SelectionPayload::Png(_)));
        if has_png && let Some(xwm) = self.xwm.as_mut() {
            let result =
                xwm.new_selection(SelectionTarget::Clipboard, Some(vec![PNG_MIME_TYPE.to_owned()]));
            self.xwm_result(result);
        }
    }
}

fn write_selection_bytes(fd: OwnedFd, bytes: &[u8]) {
    let mut file = std::fs::File::from(fd);
    let mut offset = 0usize;
    let deadline = Instant::now() + CLIPBOARD_WRITE_TIMEOUT;
    while offset < bytes.len() {
        match file.write(&bytes[offset..]) {
            Ok(0) => break,
            Ok(written) => offset += written,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    log::warn!("Timed out writing PNG clipboard selection");
                    break;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(_) => break,
        }
    }
}

impl DataControlHandler for State {
    fn data_control_state(&mut self) -> &mut DataControlState {
        &mut self.data_device.control
    }
}

impl WlrDataControlHandler for State {
    fn data_control_state(&mut self) -> &mut WlrDataControlState {
        &mut self.data_device.wlr_control
    }
}

pub(super) fn root_surface(surface: &WlSurface) -> WlSurface {
    let mut root = surface.clone();
    while let Some(parent) = smithay::wayland::compositor::get_parent(&root) {
        root = parent;
    }
    root
}

fn same_surface_tree(a: &WlSurface, b: &WlSurface) -> bool {
    root_surface(a) == root_surface(b)
}

impl DataDeviceHandler for State {
    fn data_device_state(&mut self) -> &mut DataDeviceState {
        &mut self.data_device.state
    }

    fn allow_dnd(&mut self, seat: &Seat<Self>, origin: &WlSurface, serial: Serial) -> bool {
        !self.session_lock.active()
            && seat == &self.seat
            && origin
                .client()
                .is_some_and(|client| client.get_data::<super::ClientState>().is_some())
            && self.input_activity == InputActivity::Enabled
            && !self.outputs.is_empty()
            && self.interaction.is_none()
            && self.data_device.drag.is_none()
            && self.surface_origin(origin).is_some()
            && ((self.pointer_present
                && self.pointer.has_grab(serial)
                && self.pointer.grab_start_data().is_some_and(|start| {
                    start
                        .focus
                        .as_ref()
                        .is_some_and(|(surface, _)| same_surface_tree(surface, origin))
                }))
                || self
                    .touch_action(serial)
                    .is_some_and(|(_, _, surface)| same_surface_tree(&surface, origin)))
    }

    fn allow_selection(&mut self, seat: &Seat<Self>, serial: Serial) -> bool {
        if self.session_lock.active() || self.input_activity != InputActivity::Enabled {
            return false;
        }
        if seat != &self.seat {
            return self.allow_agent_selection(seat, serial);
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
            || self.input_serials.delivered(serial, &focus.id()).is_some()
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

impl super::WaylandServer {
    /// Offer compositor-owned PNG bytes on the seat clipboard (`image/png`).
    /// Updates focused `wl_data_device` clients and `wlr_data_control` / `ext_data_control`
    /// listeners.
    pub fn set_clipboard_png(&mut self, png: Arc<[u8]>) {
        if self.state.session_lock.active() || png.is_empty() {
            return;
        }
        set_data_device_selection::<State>(
            &self.state.data_device.display,
            &self.state.seat,
            vec![PNG_MIME_TYPE.to_owned()],
            SelectionPayload::Png(png),
        );
        self.state.sync_compositor_selection_to_xwm();
    }

    /// Enable standard xdg-toplevel-drag v1 with pointer and touch window moves.
    pub fn enable_toplevel_drag(&mut self) {
        assert!(self.state.data_device.toplevel_drag.is_none());
        self.state.data_device.toplevel_drag = Some(
            smithay::wayland::xdg_toplevel_drag::XdgToplevelDragManager::new::<State>(
                &self.display.handle(),
            ),
        );
    }
}

impl smithay::wayland::xdg_toplevel_drag::XdgToplevelDragHandler for State {
    fn xdg_toplevel_drag_state(
        &mut self,
    ) -> &mut smithay::wayland::xdg_toplevel_drag::XdgToplevelDragManager {
        self.data_device.toplevel_drag.as_mut().unwrap()
    }

    fn toplevel_drag_attached(&mut self, _: smithay::wayland::xdg_toplevel_drag::ToplevelDrag) {
        self.refresh_toplevel_drag();
    }
}
