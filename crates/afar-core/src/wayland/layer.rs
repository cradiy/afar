use smithay::{
    backend::{input::InputTime, renderer::utils::with_renderer_surface_state},
    output::Output,
    reexports::wayland_server::{DisplayHandle, protocol::wl_output::WlOutput},
    utils::{Logical, Point, Rectangle, Serial, Size},
    wayland::shell::{
        wlr_layer::{
            Anchor, ExclusiveZone, KeyboardInteractivity, Layer, LayerSurface,
            LayerSurfaceCachedState, LayerSurfaceConfigure, WlrLayerShellHandler,
            WlrLayerShellState,
        },
        xdg::PopupSurface,
    },
};

use super::{
    ClientState, InputActivity, ObjectId, Resource, State, WaylandServer, WindowId, WlSurface,
    scene::SceneOwner,
};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct LayerId {
    pub surface: ObjectId,
    role: ObjectId,
}

pub(super) struct Layers {
    shell: WlrLayerShellState,
    pub surfaces: Vec<Surface>,
    pub restore: Option<WindowId>,
}

pub(super) struct Surface {
    pub id: LayerId,
    pub native: LayerSurface,
    pub mapped: bool,
    pub generation: u64,
    committed: bool,
    closed: bool,
    pub location: Option<Point<i32, Logical>>,
    pub output: Option<smithay::output::WeakOutput>,
    in_flight: Option<Serial>,
    layout: Option<LayerSurfaceCachedState>,
    content_size: Option<Size<i32, Logical>>,
}

impl Layers {
    pub fn new(display: &DisplayHandle) -> Self {
        Self {
            shell: WlrLayerShellState::new_with_filter::<State, _>(
                display,
                ClientState::is_unrestricted,
            ),
            surfaces: Vec::new(),
            restore: None,
        }
    }
}

impl Surface {
    fn state(&self) -> LayerSurfaceCachedState {
        self.native.with_cached_state(|state| *state)
    }

    fn close(&mut self) {
        if !self.closed && self.native.alive() {
            self.native.send_close();
        }
        self.closed = true;
        self.mapped = false;
        self.location = None;
    }
}

impl WaylandServer {
    /// Usable logical output area after committed, mapped layer reservations.
    /// Fullscreen continues to use the complete output.
    pub fn output_work_area(&self) -> Option<Rectangle<i32, Logical>> {
        self.state.outputs.focused().map(|output| output.work_area)
    }
}

impl State {
    pub(super) fn layer(&self, id: &LayerId) -> Option<&Surface> {
        self.layers
            .surfaces
            .iter()
            .find(|surface| surface.id == *id)
    }

    pub(super) fn layer_origin(&self, root: &ObjectId) -> Option<Point<f64, Logical>> {
        if self.session_lock.active() {
            return None;
        }
        self.layers
            .surfaces
            .iter()
            .find(|surface| surface.id.surface == *root && surface.mapped && !surface.closed)
            .and_then(|surface| surface.location.map(|location| location.to_f64()))
    }

    pub(super) fn scene_layers<'a>(
        &'a self,
        layer: Layer,
        output: Option<&'a smithay::output::WeakOutput>,
    ) -> impl Iterator<Item = &'a Surface> {
        self.layers.surfaces.iter().rev().filter(move |surface| {
            surface.mapped
                && !surface.closed
                && surface.location.is_some()
                && surface.state().layer == layer
                && output.is_none_or(|identity| surface.output.as_ref() == Some(identity))
        })
    }

    pub(super) fn exclusive_layer(&self) -> Option<&Surface> {
        [Layer::Overlay, Layer::Top].into_iter().find_map(|layer| {
            self.scene_layers(layer, None).find(|surface| {
                surface.state().keyboard_interactivity == KeyboardInteractivity::Exclusive
            })
        })
    }

    pub(super) fn layer_above_fullscreen(&self, surface: &Surface) -> bool {
        let owns = |owner: &SceneOwner| matches!(owner, SceneOwner::Layer(id) if *id == surface.id);
        surface.state().keyboard_interactivity == KeyboardInteractivity::Exclusive
            || self.keyboard_focus.as_ref().is_some_and(owns)
            || self
                .popup_grab
                .as_ref()
                .is_some_and(|grab| owns(grab.owner()))
    }

    pub(super) fn layer_accepts_keyboard(&self, id: &LayerId) -> bool {
        self.layer(id).is_some_and(|surface| {
            surface.mapped
                && !surface.closed
                && surface.native.alive()
                && surface.state().keyboard_interactivity != KeyboardInteractivity::None
        })
    }

    pub(super) fn focus_layer_input(&mut self, surface: &WlSurface) {
        if self.session_lock.active()
            || self.popup_grab.is_some()
            || self.input_activity != InputActivity::Enabled
        {
            return;
        }
        let Some(SceneOwner::Layer(id)) = self.surface_owner(surface) else {
            return;
        };
        if !self.layer_accepts_keyboard(&id)
            || self
                .exclusive_layer()
                .is_some_and(|exclusive| exclusive.id != id)
        {
            return;
        }
        self.activate_layer(id);
    }

    fn activate_layer(&mut self, id: LayerId) {
        if let Some(window) = self.focused_window() {
            self.layers.restore = Some(window.clone());
        }
        self.change_scene_focus(Some(SceneOwner::Layer(id)));
    }

    pub(super) fn refresh_layer_focus(&mut self) {
        if self.session_lock.active() || self.input_activity != InputActivity::Enabled {
            return;
        }
        if let Some(id) = self.exclusive_layer().map(|surface| surface.id.clone()) {
            if self
                .popup_grab
                .as_ref()
                .is_some_and(|grab| grab.owner() != &SceneOwner::Layer(id.clone()))
            {
                self.dismiss_popup_grab();
            }
            if self.keyboard_focus.as_ref() != Some(&SceneOwner::Layer(id.clone())) {
                self.activate_layer(id);
            }
        } else if match &self.keyboard_focus {
            Some(SceneOwner::Layer(id)) => !self.layer_accepts_keyboard(id),
            None => self.layers.restore.is_some(),
            Some(SceneOwner::Window(_)) => false,
        } {
            let restore = self
                .layers
                .restore
                .take()
                .filter(|id| self.eligible_scene_owner(&SceneOwner::Window(id.clone())));
            self.change_scene_focus(restore.map(SceneOwner::Window));
        }
    }

    pub(super) fn commit_layer(&mut self, root: &WlSurface) {
        let Some(surface) = self
            .layers
            .surfaces
            .iter_mut()
            .find(|surface| surface.native.wl_surface() == root && !surface.closed)
        else {
            return;
        };
        let was_mapped = surface.mapped;
        let layout = surface.state();
        let content_size = with_renderer_surface_state(root, |state| {
            state.buffer().map(|_| state.view().unwrap().dst)
        })
        .flatten();
        surface.mapped = layout.last_acked.is_some() && content_size.is_some();
        let changed = was_mapped != surface.mapped
            || !surface.committed
            || surface.content_size != content_size
            || surface
                .layout
                .as_ref()
                .is_none_or(|previous| !same_layout(previous, &layout));
        surface.layout = Some(layout);
        surface.content_size = content_size;
        surface.committed = !(was_mapped && !surface.mapped);
        if !changed {
            return;
        }
        if !was_mapped && surface.mapped {
            surface.generation += 1;
        }
        if was_mapped && !surface.mapped {
            surface.location = None;
            surface.in_flight = None;
            self.dismiss_root_popups(&root.id());
            self.clear_output_tree(&root.id());
        }
        self.arrange_layers();
        self.sync_popup_grab();
    }

    pub(super) fn remove_layer(&mut self, root: &ObjectId) {
        if !self
            .layers
            .surfaces
            .iter()
            .any(|surface| surface.id.surface == *root)
        {
            return;
        }
        self.dismiss_root_popups(root);
        self.clear_output_tree(root);
        self.layers
            .surfaces
            .retain(|surface| surface.id.surface != *root);
        self.arrange_layers();
    }

    pub(super) fn close_output_layers(&mut self, identity: &smithay::output::WeakOutput) {
        let roots: Vec<_> = self
            .layers
            .surfaces
            .iter()
            .filter(|surface| surface.output.as_ref() == Some(identity))
            .map(|surface| surface.id.surface.clone())
            .collect();
        for surface in self
            .layers
            .surfaces
            .iter_mut()
            .filter(|surface| surface.output.as_ref() == Some(identity))
        {
            surface.close();
        }
        for root in roots {
            self.dismiss_root_popups(&root);
            self.clear_output_tree(&root);
        }
        self.refresh_layer_focus();
    }

    pub(super) fn arrange_layers(&mut self) {
        let mut changed = false;
        for output in self.outputs.iter_mut() {
            let full = Rectangle::new(
                output.configuration.location,
                output.configuration.bounds().size.to_i32_round(),
            );
            let mut available = full;
            for exclusive in [true, false] {
                for layer in [Layer::Overlay, Layer::Top, Layer::Bottom, Layer::Background] {
                    for surface in &mut self.layers.surfaces {
                        if surface.closed
                            || !surface.committed
                            || surface.output.as_ref() != Some(&output.output.downgrade())
                        {
                            continue;
                        }
                        let state = surface.state();
                        let edge = exclusive_edge(&state);
                        let reserves = matches!(state.exclusive_zone, ExclusiveZone::Exclusive(_))
                            && edge.is_some();
                        if state.layer != layer || reserves != exclusive {
                            continue;
                        }
                        let area = if state.exclusive_zone == ExclusiveZone::DontCare {
                            full
                        } else {
                            available
                        };
                        let actual = surface.mapped.then(|| {
                            with_renderer_surface_state(surface.native.wl_surface(), |state| {
                                state.view().unwrap().dst
                            })
                            .unwrap()
                        });
                        let Some((configured, location)) = geometry(&state, area, actual) else {
                            surface.close();
                            continue;
                        };
                        surface.location = surface.mapped.then_some(location);
                        surface
                            .native
                            .with_pending_state(|pending| pending.size = Some(configured));
                        if surface.in_flight.is_none() {
                            surface.in_flight = surface.native.send_pending_configure();
                        }
                        if surface.mapped
                            && let ExclusiveZone::Exclusive(amount) = state.exclusive_zone
                            && let Some(edge) = edge
                        {
                            reserve(&mut available, edge, amount, &state);
                        }
                    }
                }
            }
            if output.work_area != available {
                if self
                    .move_drop
                    .as_ref()
                    .and_then(|drop| self.windows.get(&drop.window.surface))
                    .is_some_and(|window| window.output.as_ref() == Some(&output.output))
                {
                    self.move_drop = None;
                }
                changed = true;
                output.work_area = available;
            }
        }
        if changed {
            self.reconfigure_window_modes();
            self.placement_update = true;
        }
        let roots: Vec<_> = self
            .layers
            .surfaces
            .iter()
            .map(|surface| surface.native.wl_surface().clone())
            .collect();
        for root in roots {
            self.refresh_output_tree(&root);
            self.refresh_root_popups(&root.id());
        }
        self.refresh_layer_focus();
        if self.activation.has_pending() && self.exclusive_layer().is_none() {
            self.placement_update = true;
        }
        self.refresh_input_popup();
        self.refresh_pointer(InputTime::now());
        self.output_update = true;
    }
}

impl WlrLayerShellHandler for State {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layers.shell
    }

    fn new_layer_surface(
        &mut self,
        native: LayerSurface,
        output: Option<WlOutput>,
        _: Layer,
        _: String,
    ) {
        let assigned = match output {
            Some(resource) => Output::from_resource(&resource)
                .and_then(|output| self.outputs.get(&output.downgrade())),
            None => self.outputs.focused(),
        }
        .map(|output| output.output.downgrade());
        let closed = assigned.is_none();
        let mut surface = Surface {
            id: LayerId {
                surface: native.wl_surface().id(),
                role: native.shell_surface().id(),
            },
            native,
            mapped: false,
            generation: 0,
            committed: false,
            closed: false,
            location: None,
            output: assigned,
            in_flight: None,
            layout: None,
            content_size: None,
        };
        if closed {
            surface.close();
        }
        let root = surface.native.wl_surface().clone();
        self.layers.surfaces.push(surface);
        self.refresh_surface_tree_preferences(&root);
    }

    fn ack_configure(&mut self, root: WlSurface, configure: LayerSurfaceConfigure) {
        if let Some(surface) = self
            .layers
            .surfaces
            .iter_mut()
            .find(|surface| surface.native.wl_surface() == &root)
            && surface
                .in_flight
                .is_some_and(|serial| configure.serial >= serial)
        {
            surface.in_flight = None;
            if !surface.closed && surface.committed {
                surface.in_flight = surface.native.send_pending_configure();
            }
        }
    }

    fn layer_destroyed(&mut self, native: LayerSurface) {
        self.remove_layer(&native.wl_surface().id());
    }

    fn new_popup(&mut self, parent: LayerSurface, popup: PopupSurface) {
        self.attach_layer_popup(parent, popup);
    }
}

fn exclusive_edge(state: &LayerSurfaceCachedState) -> Option<Anchor> {
    if let Some(edge) = state.exclusive_edge {
        return Some(edge);
    }
    [Anchor::TOP, Anchor::BOTTOM, Anchor::LEFT, Anchor::RIGHT]
        .into_iter()
        .find(|edge| {
            let perpendicular = if edge.intersects(Anchor::TOP | Anchor::BOTTOM) {
                Anchor::LEFT | Anchor::RIGHT
            } else {
                Anchor::TOP | Anchor::BOTTOM
            };
            state.anchor == *edge || state.anchor == (*edge | perpendicular)
        })
}

fn same_layout(a: &LayerSurfaceCachedState, b: &LayerSurfaceCachedState) -> bool {
    (
        a.size,
        a.anchor,
        a.exclusive_zone,
        a.exclusive_edge,
        a.keyboard_interactivity,
        a.layer,
    ) == (
        b.size,
        b.anchor,
        b.exclusive_zone,
        b.exclusive_edge,
        b.keyboard_interactivity,
        b.layer,
    ) && (a.margin.top, a.margin.right, a.margin.bottom, a.margin.left)
        == (b.margin.top, b.margin.right, b.margin.bottom, b.margin.left)
}

fn geometry(
    state: &LayerSurfaceCachedState,
    area: Rectangle<i32, Logical>,
    actual: Option<Size<i32, Logical>>,
) -> Option<(Size<i32, Logical>, Point<i32, Logical>)> {
    let axis = |start: i32,
                extent: i32,
                requested: u32,
                actual: Option<i32>,
                near: bool,
                far: bool,
                near_margin: i32,
                far_margin: i32|
     -> Option<(i32, i32)> {
        let low = i64::from(start) + if near { i64::from(near_margin) } else { 0 };
        let high =
            i64::from(start) + i64::from(extent) - if far { i64::from(far_margin) } else { 0 };
        let size = if requested == 0 {
            high - low
        } else {
            i64::from(requested).min(high - low)
        };
        if size <= 0 {
            return None;
        }
        let used = actual.map(i64::from).unwrap_or(size);
        let position = match (near, far) {
            (true, false) => low,
            (false, true) => high - used,
            _ => low + (high - low - used) / 2,
        };
        Some((i32::try_from(size).ok()?, i32::try_from(position).ok()?))
    };
    let (w, x) = axis(
        area.loc.x,
        area.size.w,
        state.size.w,
        actual.map(|size| size.w),
        state.anchor.contains(Anchor::LEFT),
        state.anchor.contains(Anchor::RIGHT),
        state.margin.left,
        state.margin.right,
    )?;
    let (h, y) = axis(
        area.loc.y,
        area.size.h,
        state.size.h,
        actual.map(|size| size.h),
        state.anchor.contains(Anchor::TOP),
        state.anchor.contains(Anchor::BOTTOM),
        state.margin.top,
        state.margin.bottom,
    )?;
    Some(((w, h).into(), (x, y).into()))
}

fn reserve(
    area: &mut Rectangle<i32, Logical>,
    edge: Anchor,
    amount: u32,
    state: &LayerSurfaceCachedState,
) {
    let (extent, start, margin, near) = match edge {
        Anchor::TOP => (&mut area.size.h, &mut area.loc.y, state.margin.top, true),
        Anchor::BOTTOM => (
            &mut area.size.h,
            &mut area.loc.y,
            state.margin.bottom,
            false,
        ),
        Anchor::LEFT => (&mut area.size.w, &mut area.loc.x, state.margin.left, true),
        Anchor::RIGHT => (&mut area.size.w, &mut area.loc.x, state.margin.right, false),
        _ => unreachable!("exclusive edges contain one bit"),
    };
    // Reservations must leave ordinary windows a reachable logical pixel.
    let amount =
        (i64::from(amount) + i64::from(margin)).clamp(0, i64::from((*extent - 1).max(0))) as i32;
    if near {
        *start += amount;
    }
    *extent -= amount;
}
