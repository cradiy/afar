use std::sync::Mutex;

use afar_protocols::afar_appmenu::server::{
    afar_appmenu_manager_v1::{self as native_manager, AfarAppmenuManagerV1},
    afar_appmenu_v1::{self as native_menu, AfarAppmenuV1},
};
use afar_protocols::appmenu::server::{
    org_kde_kwin_appmenu::{self as menu, OrgKdeKwinAppmenu},
    org_kde_kwin_appmenu_manager::{self as manager, OrgKdeKwinAppmenuManager},
};
use smithay::{
    reexports::wayland_server::{
        Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, backend::ClientId,
    },
    wayland::compositor::with_states,
};

use super::{
    ObjectId, Resource, State, WaylandServer, Window, WindowChange, WindowId, WindowMapping,
    WlSurface, window::WindowRole,
};

/// Client-advertised session-bus address. The shell owns D-Bus communication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppMenuAddress {
    pub service_name: String,
    pub object_path: String,
}

#[derive(Default)]
struct Association {
    owner: Option<ObjectId>,
    address: Option<AppMenuAddress>,
}

pub(super) struct MenuSurface(WlSurface);

#[derive(Debug)]
pub(super) struct NativeMenu {
    resource: AfarAppmenuV1,
    publication: Option<Publication>,
}

#[derive(Debug)]
struct Publication {
    address: AppMenuAddress,
    serial: u32,
    generation: u64,
    presented: bool,
}

impl NativeMenu {
    fn set_presented(&mut self, presented: bool) {
        if let Some(publication) = &mut self.publication
            && publication.presented != presented
        {
            publication.presented = presented;
            let mode = if presented {
                native_menu::Mode::Global
            } else {
                native_menu::Mode::Local
            };
            self.resource.presentation(publication.serial, mode);
        }
    }
}

pub(super) fn register(display: &DisplayHandle) {
    display.create_global::<State, OrgKdeKwinAppmenuManager, _>(2, ());
}

impl Window {
    /// Menu metadata belongs to this native toplevel's wl_surface, independently
    /// of mapping. It is not inherited from a parent, popup or subsurface.
    pub fn app_menu(&self) -> Option<AppMenuAddress> {
        self.native()?;
        with_states(self.surface(), |states| {
            states
                .data_map
                .get::<Mutex<Association>>()
                .and_then(|data| data.lock().unwrap().address.clone())
        })
    }

    pub fn native_app_menu(&self) -> Option<(&AppMenuAddress, u64)> {
        let publication = self.native_app_menu.as_ref()?.publication.as_ref()?;
        Some((&publication.address, publication.generation))
    }

    pub(super) fn revoke_app_menu_presentation(&mut self) {
        if let Some(menu) = &mut self.native_app_menu {
            menu.set_presented(false);
        }
    }
}

impl WaylandServer {
    /// Advertise the app menu manager once the session owner can broker presentation.
    pub fn enable_native_app_menu(&mut self) {
        self.display
            .handle()
            .create_global::<State, AfarAppmenuManagerV1, _>(1, ());
    }

    pub fn set_app_menu_presented(
        &mut self,
        mapping: &WindowMapping,
        generation: u64,
        presented: bool,
    ) -> bool {
        let Some(menu) = self
            .state
            .windows
            .get_mut(&mapping.id().surface)
            .filter(|window| window.matches_mapping(mapping))
            .and_then(|window| window.native_app_menu.as_mut())
            .filter(|menu| {
                menu.publication
                    .as_ref()
                    .is_some_and(|publication| publication.generation == generation)
            })
        else {
            return false;
        };
        menu.set_presented(presented);
        true
    }

    pub fn revoke_app_menu_presentations(&mut self) {
        for window in self.state.windows.values_mut() {
            window.revoke_app_menu_presentation();
        }
    }
}

fn valid_address(service: &str, path: &str) -> bool {
    let unique = service.starts_with(':');
    let name = service.strip_prefix(':').unwrap_or(service);
    service.len() <= 255
        && name.contains('.')
        && name.split('.').all(|part| {
            !part.is_empty()
                && (unique || !part.as_bytes()[0].is_ascii_digit())
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        })
        && (path == "/"
            || path.strip_prefix('/').is_some_and(|path| {
                path.split('/').all(|part| {
                    !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                })
            }))
}

impl GlobalDispatch<OrgKdeKwinAppmenuManager, ()> for State {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<OrgKdeKwinAppmenuManager>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(resource, ());
    }
}

impl Dispatch<OrgKdeKwinAppmenuManager, ()> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &OrgKdeKwinAppmenuManager,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let manager::Request::Create { id, surface } = request {
            init.init(id, MenuSurface(surface));
        }
    }
}

impl Dispatch<OrgKdeKwinAppmenu, MenuSurface> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        resource: &OrgKdeKwinAppmenu,
        request: menu::Request,
        data: &MenuSurface,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let menu::Request::SetAddress {
            service_name,
            object_path,
        } = request
        else {
            return;
        };
        // AppMenu objects may outlive their surface.
        if !data.0.is_alive() {
            return;
        }
        let address = if valid_address(&service_name, &object_path) {
            Some(AppMenuAddress {
                service_name,
                object_path,
            })
        } else {
            log::warn!("Invalid AppMenu address for surface {:?}", data.0.id());
            None
        };
        let changed = with_states(&data.0, |states| {
            states
                .data_map
                .insert_if_missing(|| Mutex::new(Association::default()));
            let mut association = states
                .data_map
                .get::<Mutex<Association>>()
                .unwrap()
                .lock()
                .unwrap();
            association.owner = Some(resource.id());
            let changed = association.address != address;
            association.address = address;
            changed
        });
        if changed {
            state.observe_surface(&data.0.id(), WindowChange::Full);
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, resource: &OrgKdeKwinAppmenu, data: &MenuSurface) {
        let changed = with_states(&data.0, |states| {
            let Some(association) = states.data_map.get::<Mutex<Association>>() else {
                return false;
            };
            let mut association = association.lock().unwrap();
            if association.owner.as_ref() != Some(&resource.id()) {
                return false;
            }
            association.owner = None;
            association.address.take().is_some()
        });
        if changed {
            state.observe_surface(&data.0.id(), WindowChange::Full);
        }
    }
}

impl GlobalDispatch<AfarAppmenuManagerV1, ()> for State {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<AfarAppmenuManagerV1>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(resource, ());
    }
}

impl Dispatch<AfarAppmenuManagerV1, ()> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        manager: &AfarAppmenuManagerV1,
        request: native_manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let native_manager::Request::GetMenu { id, toplevel } = request else {
            return;
        };
        let role = WindowRole::Native(toplevel.id());
        let window = state
            .windows
            .values_mut()
            .find(|window| window.id.role == role);
        let menu = init.init(id, window.as_ref().map(|window| window.id.clone()));
        match window {
            Some(window) if window.native_app_menu.is_none() => {
                window.native_app_menu = Some(Box::new(NativeMenu {
                    resource: menu,
                    publication: None,
                }));
            }
            Some(_) => manager.post_error(
                native_manager::Error::AlreadyExists,
                "Toplevel already has an Afar menu",
            ),
            None => manager.post_error(
                native_manager::Error::InvalidToplevel,
                "Toplevel is not live",
            ),
        }
    }
}

impl Dispatch<AfarAppmenuV1, Option<WindowId>> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        resource: &AfarAppmenuV1,
        request: native_menu::Request,
        data: &Option<WindowId>,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let Some(id) = data else {
            return;
        };
        let Some(menu) = state
            .windows
            .get_mut(&id.surface)
            .filter(|window| window.id == *id)
            .and_then(|window| window.native_app_menu.as_mut())
            .filter(|menu| menu.resource == *resource)
        else {
            return;
        };
        let serial = match request {
            native_menu::Request::SetAddress {
                serial,
                bus_name,
                object_path,
            } => {
                if !valid_address(&bus_name, &object_path) {
                    resource.post_error(
                        native_menu::Error::InvalidAddress,
                        "Invalid D-Bus menu address",
                    );
                    return;
                }
                state.app_menu_sequence = state
                    .app_menu_sequence
                    .checked_add(1)
                    .expect("app menu publication sequence exhausted");
                menu.publication = Some(Publication {
                    address: AppMenuAddress {
                        service_name: bus_name,
                        object_path,
                    },
                    serial,
                    generation: state.app_menu_sequence,
                    presented: false,
                });
                serial
            }
            native_menu::Request::Clear { serial } => {
                menu.publication = None;
                serial
            }
            _ => return,
        };
        resource.presentation(serial, native_menu::Mode::Local);
        state.observe_window(id, WindowChange::Full);
    }

    fn destroyed(state: &mut Self, _: ClientId, resource: &AfarAppmenuV1, data: &Option<WindowId>) {
        let Some(id) = data else {
            return;
        };
        if let Some(window) = state.windows.get_mut(&id.surface)
            && window.id == *id
            && window
                .native_app_menu
                .as_ref()
                .is_some_and(|menu| menu.resource == *resource)
        {
            let retired = window.native_app_menu.take().unwrap();
            if retired.publication.is_some() {
                state.observe_window(id, WindowChange::Full);
            }
        }
    }
}
