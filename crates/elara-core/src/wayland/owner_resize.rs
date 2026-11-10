use smithay::utils::{Logical, Point, Serial, Size};

use super::{Resource, State, WaylandServer, WindowId, WlSurface, interaction::constrain_size};

#[derive(Debug)]
pub(super) struct OwnerResize {
    serial: Serial,
    sent: Size<i32, Logical>,
    pub(super) desired: Size<i32, Logical>,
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
        if self.session_locked() {
            return false;
        }
        if self.state.window_geometry_busy(id) {
            return false;
        }
        let Some(window) = self.window(id).filter(|window| {
            window.location.is_some()
                && !window.is_minimized()
                && window.accepts_floating_operation()
                && window.resize.is_none()
        }) else {
            return false;
        };
        if let Some(x11) = window.x11() {
            let base = x11.last_configure().size;
            let size = super::xwm::constrain_size(x11, adjusted(base, delta));
            if size == base {
                return false;
            }
            self.configure_window(id, size);
            return true;
        }
        let native = window.native().unwrap();
        let base = window
            .owner_resize
            .as_ref()
            .map_or_else(|| window.geometry().unwrap().size, |resize| resize.desired);
        let size = constrain_size(native, adjusted(base, delta));
        if size == base {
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
        } else {
            let serial = self
                .configure_window(id, size)
                .expect("placed native window has an initial configure");
            self.state
                .windows
                .get_mut(&id.surface)
                .unwrap()
                .owner_resize = Some(OwnerResize {
                serial,
                sent: size,
                desired: size,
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
        if resize.desired == resize.sent {
            return;
        }
        let native = window.native().unwrap();
        let size = constrain_size(native, resize.desired);
        if size == window.geometry().unwrap().size {
            return;
        }
        native.with_pending_state(|state| state.size = Some(size));
        window.owner_resize = Some(OwnerResize {
            serial: native.send_configure(),
            sent: size,
            desired: size,
        });
    }
}
