use std::sync::Mutex;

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

use super::{ObjectId, Resource, State, Window, WindowChange, WlSurface};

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
