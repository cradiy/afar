use smithay::{
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel,
    utils::{Logical, Point, Serial, Size},
};

use super::{Resource, State, WaylandServer, WindowId, WlSurface};

#[derive(Debug)]
pub(super) struct OwnerResize {
    serial: Serial,
    sent: Size<i32, Logical>,
    pub(super) desired: Size<i32, Logical>,
    sent_tiled: bool,
    desired_tiled: bool,
    sent_user_resize: bool,
    desired_user_resize: bool,
}

impl OwnerResize {
    pub(super) fn new_floating(serial: Serial, size: Size<i32, Logical>) -> Self {
        Self {
            serial,
            sent: size,
            desired: size,
            sent_tiled: false,
            desired_tiled: false,
            sent_user_resize: false,
            desired_user_resize: false,
        }
    }
}

fn adjusted(size: Size<i32, Logical>, delta: Point<i32, Logical>) -> Size<i32, Logical> {
    (
        size.w.saturating_add(delta.x).max(1),
        size.h.saturating_add(delta.y).max(1),
    )
        .into()
}

impl WaylandServer {
    /// Adjusts a placed floating window's logical size by a relative amount,
    /// with delta.x changing width and delta.y height, respecting committed
    /// client constraints. Native requests accumulate until
    /// the previous configure commits; one latest intent is retained per window.
    /// A client's chosen commit size becomes the next idle operation's base.
    /// Grabs owning this window and pending mode transitions reject this operation.
    /// Returns whether a different size intent was accepted, not presented.
    pub fn resize_window(&mut self, id: &WindowId, delta: Point<i32, Logical>) -> bool {
        let Some(base) = self.owner_size_base(id) else {
            return false;
        };
        self.request_window_size(id, base, adjusted(base, delta))
    }

    /// Sets a placed floating window's logical size intent using committed
    /// constraints. Native requests coalesce behind the in-flight configure;
    /// X11 uses its existing configure path. Acceptance does not imply client
    /// commit or presentation. Dimensions must be positive; user interactions
    /// and mode transitions retain ownership.
    pub fn set_window_size(&mut self, id: &WindowId, size: Size<i32, Logical>) -> bool {
        assert!(
            size.w > 0 && size.h > 0,
            "size intent dimensions must be positive"
        );
        let Some(base) = self.owner_size_base(id) else {
            return false;
        };
        self.request_window_size(id, base, size)
    }

    fn owner_size_base(&self, id: &WindowId) -> Option<Size<i32, Logical>> {
        if self.session_locked() || self.state.window_geometry_busy(id) {
            return None;
        }
        let window = self.window(id).filter(|window| {
            window.location.is_some()
                && !window.is_minimized()
                && window.accepts_floating_operation()
                && window.resize.is_none()
        })?;
        Some(if let Some(x11) = window.x11() {
            let mut size = x11.last_configure().size;
            size.h = size.h.saturating_add(window.titlebar_height);
            size
        } else {
            window
                .owner_resize
                .as_ref()
                .map_or_else(|| window.geometry().unwrap().size, |resize| resize.desired)
        })
    }

    fn request_window_size(
        &mut self,
        id: &WindowId,
        base: Size<i32, Logical>,
        requested: Size<i32, Logical>,
    ) -> bool {
        let window = self.window(id).unwrap();
        let size = window.size_constraints().constrain(requested);
        let changed = self.apply_window_size(id, base, size, true);
        if changed {
            self.state
                .windows
                .get_mut(&id.surface)
                .unwrap()
                .floating
                .user_size = Some(size);
        }
        changed
    }

    pub(super) fn apply_window_size(
        &mut self,
        id: &WindowId,
        base: Size<i32, Logical>,
        size: Size<i32, Logical>,
        user_resize: bool,
    ) -> bool {
        let window = self.window(id).unwrap();
        let tiled = window.tiled.is_some();
        if window.x11().is_some() {
            if size == base {
                return false;
            }
            self.configure_normal_window(id, size);
            return true;
        }
        let native = window.native().unwrap();
        let previous_tiled = window.owner_resize.as_ref().map_or_else(
            || {
                native.with_pending_state(|state| {
                    state.states.contains(xdg_toplevel::State::TiledLeft)
                })
            },
            |resize| resize.desired_tiled,
        );
        if size == base && tiled == previous_tiled {
            return false;
        }
        self.state.observe_window(id, super::WindowChange::Geometry);
        if let Some(resize) = &mut self
            .state
            .windows
            .get_mut(&id.surface)
            .unwrap()
            .owner_resize
        {
            resize.desired = size;
            resize.desired_tiled = tiled;
            resize.desired_user_resize = user_resize;
        } else {
            let serial = self
                .configure_normal_window(id, size)
                .expect("placed native window has an initial configure");
            self.state
                .windows
                .get_mut(&id.surface)
                .unwrap()
                .owner_resize = Some(OwnerResize {
                serial,
                sent: size,
                desired: size,
                sent_tiled: tiled,
                desired_tiled: tiled,
                sent_user_resize: user_resize,
                desired_user_resize: user_resize,
            });
        }
        true
    }
}

impl State {
    pub(super) fn commit_owner_resize(&mut self, surface: &WlSurface) {
        let Some(window) = self.windows.get_mut(&surface.id()) else {
            return;
        };
        let Some(resize) = &window.owner_resize else {
            return;
        };
        let committed = window
            .native()
            .unwrap()
            .with_cached_state(|state| state.last_acked.as_ref().map(|c| c.serial));
        if !committed.is_some_and(|serial| serial >= resize.serial) {
            return;
        }
        self.placement_update = true;
        let resize = window.owner_resize.take().unwrap();
        if resize.sent_user_resize && window.floating.user_size == Some(resize.sent) {
            window.floating.user_size = Some(window.geometry().unwrap().size);
        }
        let surface_id = surface.id();
        if resize.desired == resize.sent && resize.desired_tiled == resize.sent_tiled {
            window.complete_size_motion(self.animations.enabled());
            self.reanchor_unsnap_commit(&surface_id);
            return;
        }
        let size = window.size_constraints().constrain(resize.desired);
        if size == window.geometry().unwrap().size && resize.desired_tiled == resize.sent_tiled {
            window.complete_size_motion(self.animations.enabled());
            self.reanchor_unsnap_commit(&surface_id);
            return;
        }
        let titlebar_height = window.titlebar_height;
        let native = window.native().unwrap();
        let content_size = super::Window::content_size_for_outer(size, titlebar_height);
        native.with_pending_state(|state| {
            super::layout::set_tiled_states(state, resize.desired_tiled);
            state.size = Some(content_size);
        });
        window.owner_resize = Some(OwnerResize {
            serial: native.send_configure(),
            sent: size,
            desired: size,
            sent_tiled: resize.desired_tiled,
            desired_tiled: resize.desired_tiled,
            sent_user_resize: resize.desired_user_resize,
            desired_user_resize: resize.desired_user_resize,
        });
        self.reanchor_unsnap_commit(&surface_id);
    }
}
