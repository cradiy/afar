use std::{
    collections::{HashMap, HashSet},
    hash::{Hash, Hasher},
    rc::Rc,
};

use smithay::{
    backend::{renderer::utils::RendererSurfaceStateUserData, winit::WinitEvent},
    output::{Mode, Output, PhysicalProperties, Scale, Subpixel, WeakOutput},
    reexports::wayland_server::backend::{ClientId, GlobalId},
    utils::{IsAlive, Logical, Physical, Point, Rectangle, Size, Transform},
    wayland::{
        compositor::{TraversalAction, get_parent, with_surface_tree_downward},
        output::{OutputGlobal, OutputHandler},
    },
};

use super::{CursorImage, ObjectId, Resource, State, WaylandServer, WindowId, WlSurface};

/// Policy ownership across continuous output-instance replacement.
/// A removed output and a later output with the same name have distinct identities.
#[derive(Debug, Clone)]
pub struct OutputLayoutId(Rc<()>);

impl PartialEq for OutputLayoutId {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for OutputLayoutId {}
impl Hash for OutputLayoutId {
    fn hash<H: Hasher>(&self, state: &mut H) {
        Rc::as_ptr(&self.0).hash(state);
    }
}

/// Client-visible geometry of one output. Mode dimensions are in scanout
/// orientation; the transform describes how it is viewed on the desktop.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OutputConfiguration {
    pub size: Size<i32, Physical>,
    pub refresh_millihertz: i32,
    pub scale: f64,
    pub location: Point<i32, Logical>,
    pub transform: Transform,
}

impl OutputConfiguration {
    fn geometry_changed(self, other: Self) -> bool {
        self.size != other.size
            || self.scale != other.scale
            || self.location != other.location
            || self.transform != other.transform
    }

    fn mode(self) -> Mode {
        Mode {
            size: self.size,
            refresh: self.refresh_millihertz,
        }
    }
    pub(super) fn absolute_location(self, position: Point<f64, Physical>) -> Point<f64, Logical> {
        let position = self
            .transform
            .transform_point_in(position, &self.size.to_f64());
        self.oriented_location(position)
    }

    pub(super) fn oriented_location(self, position: Point<f64, Physical>) -> Point<f64, Logical> {
        self.clamp_input(position.to_logical(self.scale) + self.location.to_f64())
    }

    pub(super) fn clamp_input(self, point: Point<f64, Logical>) -> Point<f64, Logical> {
        let bounds = self.bounds();
        // Keep the half-open edge inside after translation and wl_fixed encoding.
        let axis = |value: f64, low: f64, length: f64| {
            value.clamp(low, (low + length - 1. / 256.).max(low))
        };
        (
            axis(point.x, bounds.loc.x, bounds.size.w),
            axis(point.y, bounds.loc.y, bounds.size.h),
        )
            .into()
    }

    /// Desktop logical bounds of the complete output, before shell reservations.
    pub fn bounds(self) -> Rectangle<f64, Logical> {
        Rectangle::new(
            self.location.to_f64(),
            self.oriented_size().to_f64().to_logical(self.scale),
        )
    }

    /// Pixel dimensions in desktop orientation, before applying scale.
    pub fn oriented_size(self) -> Size<i32, Physical> {
        self.transform.transform_size(self.size)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum OutputModeSet {
    /// A virtual output whose current mode replaces its previous mode.
    Dynamic,
    /// Connector modes remain available when the selected mode changes.
    Fixed {
        modes: Vec<Mode>,
        preferred: Option<Mode>,
    },
}

/// Identity and mode policy for one published output instance.
#[derive(Debug, Clone)]
pub struct OutputDescription {
    pub name: String,
    pub description: String,
    pub physical: PhysicalProperties,
    pub modes: OutputModeSet,
}

impl OutputDescription {
    pub fn nested() -> Self {
        Self {
            name: "afar-nested-0".into(),
            description: "Afar nested output".into(),
            physical: PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "Afar".into(),
                model: "Nested".into(),
                serial_number: String::new(),
            },
            modes: OutputModeSet::Dynamic,
        }
    }
}

pub(super) struct RetiredOutputGlobal {
    global: GlobalId,
    clients: HashSet<ClientId>,
}

mod registry;
pub(super) use registry::Outputs;

pub(super) struct SceneOutput {
    pub(super) output: Output,
    pub(super) management_head: Option<WeakOutput>,
    layout_id: OutputLayoutId,
    global: OutputGlobal,
    pub(super) configuration: OutputConfiguration,
    pub(super) frame_generation: u64,
    trees: HashMap<ObjectId, HashMap<ObjectId, bool>>,
    pub(super) dynamic_mode: bool,
    pub(super) scaling: super::output_scale::Scaling,
    pub(super) config: super::output_scale::OutputConfigState,
    pub(super) vrr_supported: bool,
    pub(super) runtime_vrr: Option<super::OutputVrr>,
    pub(super) power: super::output_power::OutputPower,
    pub(super) scanout: Option<super::dmabuf::OutputScanout>,
    pub(super) work_area: Rectangle<i32, Logical>,
}

impl SceneOutput {
    pub(super) fn contains_tree_surface(&self, root: &ObjectId, surface: &ObjectId) -> bool {
        self.trees
            .get(root)
            .is_some_and(|tree| tree.contains_key(surface))
    }

    pub(super) fn readback_configuration(&self) -> Option<OutputConfiguration> {
        if !self.power.enabled() {
            return None;
        }
        self.configuration
            .size
            .w
            .checked_mul(self.configuration.size.h)?
            .checked_mul(4)?;
        Some(OutputConfiguration {
            size: self.configuration.oriented_size(),
            transform: Transform::Normal,
            ..self.configuration
        })
    }

    pub(super) fn invalidate_frames(&mut self) {
        self.frame_generation = self
            .frame_generation
            .checked_add(1)
            .expect("output frame generation exhausted");
    }
}

impl WaylandServer {
    fn retire_output_global(&mut self, registration: OutputGlobal) {
        registration.disable::<State>(&self.display.handle());
        self.retire_global(registration.global());
    }

    pub(super) fn retire_global(&mut self, global: GlobalId) {
        let handle = self.display.handle();
        handle.disable_global::<State>(global.clone());
        let mut clients = HashSet::new();
        handle.backend_handle().with_all_clients(|id| {
            clients.insert(id);
        });
        if clients.is_empty() {
            handle.remove_global::<State>(global);
        } else {
            // Registry removal has no acknowledgement. Retain the inert global
            // until every connection that could still bind its advertisement
            // has gone. The actual output has already been detached.
            self.retired_output_globals
                .push(RetiredOutputGlobal { global, clients });
        }
    }

    pub(super) fn retire_output_clients(&mut self, disconnected: &[ClientId]) {
        let handle = self.display.handle();
        self.retired_output_globals.retain_mut(|output| {
            for client in disconnected {
                output.clients.remove(client);
            }
            if output.clients.is_empty() {
                handle.remove_global::<State>(output.global.clone());
                false
            } else {
                true
            }
        });
    }

    pub fn output_configuration(&self) -> Option<OutputConfiguration> {
        self.state
            .outputs
            .focused()
            .map(|output| output.configuration)
    }

    /// Identity of the published output instance; retired identities never target replacements.
    pub fn output_identity(&self) -> Option<smithay::output::WeakOutput> {
        self.state
            .outputs
            .focused()
            .map(|output| output.output.downgrade())
    }

    /// Select the owner's operation target without moving windows or input focus.
    /// Retired instances cannot select a replacement, even with the same name.
    pub fn select_output(&mut self, identity: &WeakOutput) -> bool {
        if self.state.outputs.get(identity).is_none() || !self.state.outputs.focus(identity) {
            return false;
        }
        self.state.observe_output();
        true
    }

    /// Look up a live published output by its protocol name.
    pub fn output_by_name(&self, name: &str) -> Option<WeakOutput> {
        self.state
            .outputs
            .named(name)
            .map(|output| output.output.downgrade())
    }

    /// Focus `identity` and activate its topmost visible desktop window in the
    /// active space (if any).
    pub fn focus_output(&mut self, identity: &WeakOutput) -> bool {
        if self.session_locked() {
            return false;
        }
        let Some(target) = self.state.outputs.get(identity).map(|o| o.output.clone()) else {
            return false;
        };
        let output_changed = self.select_output(identity);
        let top = self
            .state
            .stacking
            .iter()
            .rev()
            .filter_map(|id| self.state.windows.get(&id.surface))
            .find(|window| {
                window.output.as_ref() == Some(&target)
                    && !window.is_minimized()
                    && self.state.window_space_visible(window, Some(identity))
                    && self.state.keyboard_eligible(window)
            })
            .map(|window| window.id.clone());
        let focus_changed = self.state.focus_keyboard_target(top);
        output_changed || focus_changed
    }

    /// Move `id`'s window branch onto `target` output, keeping floating
    /// coordinates reachable inside `target`'s work area, clearing stale tile
    /// assignments for layout reconciliation, and reconfiguring maximized or
    /// fullscreen geometry.
    pub fn move_window_to_output(&mut self, id: &WindowId, target: &WeakOutput) -> bool {
        if self.session_locked() {
            return false;
        }
        let Some((target_output, target_area)) = self
            .state
            .outputs
            .get(target)
            .map(|output| (output.output.clone(), output.work_area))
        else {
            return false;
        };
        let Some(root_id) = self.state.windows.get(&id.surface).and_then(|window| {
            (window.mapped && !self.state.spaces.is_agent(window.space))
                .then(|| self.state.window_branch_root(window).id.clone())
        }) else {
            return false;
        };
        let current_output = self.state.windows[&root_id.surface].output.clone();
        if current_output.as_ref() == Some(&target_output) {
            return false;
        }
        let old_area = current_output
            .as_ref()
            .and_then(|output| self.state.outputs.get(&output.downgrade()))
            .map(|output| output.work_area);
        let branch: Vec<WindowId> = self
            .state
            .windows
            .values()
            .filter(|window| self.state.window_branch_root(window).id == root_id)
            .map(|window| window.id.clone())
            .collect();
        let was_focused = self
            .keyboard_focus()
            .is_some_and(|focused| branch.iter().any(|member| member == focused));
        for member in &branch {
            let window = self.state.windows.get_mut(&member.surface).unwrap();
            window.output = Some(target_output.clone());
            window.tiled = None;
            window.motion = None;
            if let Some(loc) = window.location {
                let size = window.geometry().map_or((0, 0).into(), |g| g.size);
                let (rel_x, rel_y) = old_area.map_or(
                    (
                        (target_area.size.w - size.w).max(0) / 2,
                        (target_area.size.h - size.h).max(0) / 2,
                    ),
                    |old| (loc.x - old.loc.x, loc.y - old.loc.y),
                );
                let max_x = target_area.loc.x + (target_area.size.w - size.w).max(0);
                let max_y = target_area.loc.y + (target_area.size.h - size.h).max(0);
                let next_loc = Point::from((
                    (target_area.loc.x + rel_x).clamp(target_area.loc.x, max_x),
                    (target_area.loc.y + rel_y).clamp(target_area.loc.y, max_y),
                ));
                window.location = Some(next_loc);
            }
        }
        for member in &branch {
            self.state.configure_mode(&member.surface, false, None);
            let surface = self.state.windows[&member.surface].surface().clone();
            self.state.refresh_output_tree(&surface);
            self.state.refresh_surface_tree_preferences(&surface);
            self.state.refresh_foreign_toplevel(&member.surface);
            self.state
                .observe_surface(&member.surface, super::WindowChange::Full);
        }
        if was_focused {
            self.state.raise_window(&root_id);
            self.select_output(target);
        }
        self.state.refresh_stacking_order();
        self.state.refresh_window_suspensions();
        self.state.refresh_dmabuf_scanout_feedback();
        self.state.placement_update = true;
        self.state.output_update = true;
        true
    }

    pub fn outputs(&self) -> impl ExactSizeIterator<Item = (&Output, OutputConfiguration)> {
        self.state
            .outputs
            .iter()
            .map(|output| (&output.output, output.configuration))
    }

    pub fn output_layout_id(&self, identity: &WeakOutput) -> Option<OutputLayoutId> {
        self.state
            .outputs
            .get(identity)
            .map(|output| output.layout_id.clone())
    }

    pub fn output_name(&self) -> Option<String> {
        self.state
            .outputs
            .focused()
            .map(|output| output.output.name())
    }

    /// Publish a new instance. Retire the existing global before replacing its
    /// identity or capabilities. Shutdown is terminal.
    pub fn publish_output(
        &mut self,
        description: OutputDescription,
        configuration: OutputConfiguration,
    ) -> bool {
        validate_configuration(configuration);
        if !self.accepting_clients {
            return false;
        }
        assert!(
            self.state.outputs.named(&description.name).is_none(),
            "output names are unique"
        );
        let headless = self.state.outputs.is_empty();
        let output = self.install_output(
            description,
            configuration,
            super::output_scale::Scaling::new(configuration.scale),
            super::output_power::OutputPower::new(self.state.output_power.available()),
        );
        if headless {
            self.restore_headless_output(&output);
        }
        self.state.refresh_output_configuration();
        true
    }

    pub(super) fn restore_headless_output(&mut self, output: &Output) {
        self.state.assign_mapped_windows_output(None, Some(output));
        if self.state.pointer_present {
            self.state.pointer_bounds_dirty = Some(output.downgrade());
        }
    }

    pub(super) fn install_output(
        &mut self,
        description: OutputDescription,
        configuration: OutputConfiguration,
        scaling: super::output_scale::Scaling,
        power: super::output_power::OutputPower,
    ) -> Output {
        let output = Output::new_with_description(
            description.name,
            description.physical,
            description.description,
        );
        let mode = configuration.mode();
        let dynamic_mode = match description.modes {
            OutputModeSet::Dynamic => {
                output.set_preferred(mode);
                true
            }
            OutputModeSet::Fixed { modes, preferred } => {
                assert!(
                    modes.contains(&mode),
                    "current mode must be advertised by the connector"
                );
                assert!(
                    modes
                        .iter()
                        .all(|mode| mode.size.w > 0 && mode.size.h > 0 && mode.refresh >= 0)
                );
                if let Some(preferred) = preferred {
                    assert!(
                        modes.contains(&preferred),
                        "preferred mode must be advertised"
                    );
                    output.set_preferred(preferred);
                }
                for mode in modes {
                    output.add_mode(mode);
                }
                false
            }
        };
        output.change_current_state(
            Some(mode),
            Some(configuration.transform),
            Some(Scale::Fractional(configuration.scale)),
            Some(configuration.location),
        );
        let global = output.create_global_with_handle_and_filter::<State, _>(
            &self.display.handle(),
            super::ClientState::is_desktop,
        );
        self.state.outputs.insert(SceneOutput {
            output: output.clone(),
            management_head: None,
            layout_id: OutputLayoutId(Rc::new(())),
            global,
            configuration,
            frame_generation: 0,
            trees: HashMap::new(),
            dynamic_mode,
            scaling,
            config: Default::default(),
            vrr_supported: false,
            runtime_vrr: None,
            power,
            scanout: None,
            work_area: Rectangle::new(
                configuration.location,
                configuration.bounds().size.to_i32_round(),
            ),
        });
        self.state.workspaces.mark_dirty();
        output
    }

    /// Replaces a continuously connected output's advertised instance and
    /// capabilities without resetting window modes, focus or popup ownership.
    /// Actual output loss must use `remove_output` instead.
    pub fn replace_output(
        &mut self,
        identity: &WeakOutput,
        description: OutputDescription,
        mut configuration: OutputConfiguration,
    ) -> bool {
        validate_configuration(configuration);
        if !self.accepting_clients {
            return false;
        }
        let Some(previous_output) = self.state.outputs.get(identity) else {
            return false;
        };
        assert!(
            self.state
                .outputs
                .named(&description.name)
                .is_none_or(|output| output.output == *identity),
            "output names are unique"
        );
        let was_focused = self.output_identity().as_ref() == Some(identity);
        let same_name = previous_output.output.name() == description.name;
        let mut scaling = if same_name {
            previous_output.scaling
        } else {
            super::output_scale::Scaling::new(configuration.scale)
        };
        let mut previous_config = if same_name {
            previous_output.config
        } else {
            Default::default()
        };
        if previous_config.pending_mode == Some(configuration.mode()) {
            previous_config.pending_mode = None;
        }
        scaling.natural = configuration.scale;
        configuration.scale = scaling.value();
        let previous_configuration = previous_output.configuration;
        self.state
            .prepare_output_input(identity, previous_configuration, configuration);
        if previous_configuration.geometry_changed(configuration) {
            self.state.finish_output_motion(identity);
        }
        self.state.retire_output_gamma(identity);
        let previous = self.state.outputs.remove(identity).unwrap();
        previous.output.leave_all();
        self.retire_output_global(previous.global);
        let power = previous
            .power
            .replacing(self.state.output_power.available());
        let current = self.install_output(description, configuration, scaling, power);
        self.state
            .assign_mapped_windows_output(Some(&previous.output), Some(&current));
        let retired = previous.output.downgrade();
        self.state.idle.clear_output_visibility(&retired);
        self.state.forget_lock_output(&retired);
        let identity = current.downgrade();
        let inserted = self.state.outputs.get_mut(&identity).unwrap();
        inserted.layout_id = previous.layout_id;
        inserted.config = previous_config;
        inserted.vrr_supported = same_name && previous.vrr_supported;
        inserted.runtime_vrr = if same_name {
            previous.runtime_vrr
        } else {
            None
        };
        inserted.scanout = if same_name { previous.scanout } else { None };
        for surface in &mut self.state.layers.surfaces {
            if surface.output.as_ref() == Some(&retired) {
                surface.output = Some(identity.clone());
            }
        }
        for closing in &mut self.state.closing {
            if closing.output.as_ref() == Some(&retired) {
                closing.output = Some(identity.clone());
            }
        }
        self.state.bell.replace_output(&retired, &identity);
        if self.state.pointer_bounds_dirty.as_ref() == Some(&retired) {
            self.state.pointer_bounds_dirty = Some(identity.clone());
        }
        if was_focused {
            self.state.outputs.focus(&identity);
        }
        self.state.refresh_output_configuration();
        true
    }

    /// Move a batch of live outputs without changing their scale provenance.
    /// The owner supplies registered identities on the same event-loop turn.
    pub fn place_outputs(&mut self, positions: &[(WeakOutput, Point<i32, Logical>)]) -> bool {
        let mut changed = false;
        for (identity, location) in positions {
            let mut configuration = self
                .state
                .outputs
                .get(identity)
                .expect("placement target is registered")
                .configuration;
            configuration.location = *location;
            changed |= self
                .state
                .stage_output_configuration(identity, configuration);
        }
        if changed {
            self.state.refresh_output_configuration();
        }
        changed
    }

    /// Updates an existing output. A missing output or no-op emits no events.
    /// The owner supplies a positive mode and finite positive isotropic scale.
    /// Shutdown is terminal.
    pub fn configure_output(
        &mut self,
        identity: &WeakOutput,
        mut configuration: OutputConfiguration,
    ) -> bool {
        validate_configuration(configuration);
        if !self.accepting_clients {
            return false;
        }
        let Some(output) = self.state.outputs.get_mut(identity) else {
            return false;
        };
        output.scaling.natural = configuration.scale;
        configuration.scale = output.scaling.value();
        self.state
            .configure_output_effective(identity, configuration)
    }

    /// Retires output membership and the global. Constrained windows return to
    /// their saved floating placement; their pending restore size still needs a commit.
    /// Other output instances remain active. An unknown identity has no effect.
    pub fn remove_output(&mut self, identity: &WeakOutput) -> bool {
        if self.state.outputs.get(identity).is_none() {
            return false;
        }
        self.state.cancel_screenshot();
        self.state.retire_output_gamma(identity);
        self.state.finish_output_motion(identity);
        self.state.cancel_output_interaction(identity);
        self.state.cancel_output_drag(identity);
        self.state.cancel_output_touch(identity);
        let roots: Vec<_> = self
            .state
            .windows
            .values()
            .filter(|window| {
                window
                    .output
                    .as_ref()
                    .is_some_and(|output| output == identity)
            })
            .map(|window| window.id.surface.clone())
            .collect();
        for root in roots {
            self.state.dismiss_root_popups(&root);
            let id = self.state.windows[&root].id.clone();
            self.state.activation.forget_target(&id);
        }
        self.state.close_output_layers(identity);
        let loses_focus = self
            .state
            .keyboard_focus
            .as_ref()
            .and_then(|owner| self.state.scene_owner_output(owner))
            .is_some_and(|output| output.output == *identity);
        let output = self.state.outputs.remove(identity).unwrap();
        if self.state.pointer_present
            && output
                .configuration
                .bounds()
                .contains(self.state.pointer.current_location())
        {
            self.state.pointer_bounds_dirty = Some(identity.clone());
        }
        self.state
            .retire_lock_output(identity.clone(), output.configuration);
        self.state.idle.clear_output_visibility(identity);
        self.state.remove_window_modes_output(identity);
        self.state
            .assign_mapped_windows_output(Some(&output.output), None);
        self.state.observe_output();
        if loses_focus && !self.state.outputs.is_empty() {
            self.state.change_scene_focus(None);
        }
        if self.state.outputs.is_empty() {
            self.state.cancel_screenshot();
            self.state.key_filter.cancel_press();
            self.state.activation.clear();
            self.state.input_serials.clear();
        }
        self.state.workspaces.mark_dirty();
        self.state.refresh_output_captures();
        self.state.refresh_window_suspensions();
        self.state.refresh_managed_outputs();
        self.state.refresh_input_popup();
        output.output.leave_all();
        self.retire_output_global(output.global);
        self.state
            .refresh_pointer(smithay::backend::input::InputTime::now());
        self.state.output_update = true;
        self.state.placement_update = true;
        self.state.refresh_output_management();
        self.state.configure_lock_surface();
        true
    }

    /// Zero size suspends rendering while retaining the last valid output mode.
    /// Close removes the global. Later resize events cannot republish a removed
    /// output; the owner must explicitly configure a replacement backend.
    pub fn handle_output_event(&mut self, event: &WinitEvent, location: Point<i32, Logical>) {
        match event {
            WinitEvent::Resized { size, scale_factor } if !self.state.outputs.is_empty() => {
                let active = size.w > 0 && size.h > 0;
                self.set_rendering_active(active);
                if active {
                    let identity = self.output_identity().unwrap();
                    self.configure_output(
                        &identity,
                        OutputConfiguration {
                            transform: smithay::utils::Transform::Normal,
                            size: *size,
                            refresh_millihertz: self
                                .state
                                .outputs
                                .focused()
                                .unwrap()
                                .configuration
                                .refresh_millihertz,
                            scale: *scale_factor,
                            location,
                        },
                    );
                }
            }
            WinitEvent::CloseRequested => {
                if let Some(identity) = self.output_identity() {
                    self.remove_output(&identity);
                }
            }
            _ => (),
        }
    }
}

fn validate_configuration(configuration: OutputConfiguration) {
    assert!(configuration.size.w > 0 && configuration.size.h > 0);
    assert!(configuration.scale.is_finite() && configuration.scale > 0.0);
    assert!(configuration.refresh_millihertz >= 0);
}

impl State {
    pub(super) fn surface_outputs(
        &self,
        surface: &WlSurface,
    ) -> impl Iterator<Item = &SceneOutput> {
        let id = surface.id();
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        let root = root.id();
        self.outputs
            .iter()
            .filter(move |output| output.contains_tree_surface(&root, &id))
    }

    pub(super) fn window_output(&self, window: &super::Window) -> Option<&SceneOutput> {
        match &window.output {
            Some(output) => self.outputs.get(&output.downgrade()),
            None if !window.mapped => self.outputs.focused(),
            None => None,
        }
    }

    pub(super) fn scene_owner_output(
        &self,
        owner: &super::scene::SceneOwner,
    ) -> Option<&SceneOutput> {
        match owner {
            super::scene::SceneOwner::Window(id) => self.window_output(self.window(id)?),
            super::scene::SceneOwner::Layer(id) => self
                .layer(id)?
                .output
                .as_ref()
                .and_then(|output| self.outputs.get(output)),
        }
    }

    pub(super) fn scene_owner_configuration(
        &self,
        owner: &super::scene::SceneOwner,
    ) -> Option<OutputConfiguration> {
        match owner {
            super::scene::SceneOwner::Window(id) => {
                let window = self.window(id)?;
                self.window_output(window)
                    .map(|output| output.configuration)
                    .or_else(|| self.agent_spaces.configuration(window.space))
            }
            super::scene::SceneOwner::Layer(id) => self
                .layer(id)?
                .output
                .as_ref()
                .and_then(|output| self.outputs.get(output))
                .map(|output| output.configuration),
        }
    }

    fn assign_mapped_windows_output(&mut self, previous: Option<&Output>, output: Option<&Output>) {
        let mut changed = false;
        for window in self
            .windows
            .values_mut()
            .filter(|window| window.mapped && window.output.as_ref() == previous)
        {
            if window.output.as_ref() != output {
                changed = true;
                window.output = output.cloned();
                if let Some(changes) = &mut self.observations {
                    changes
                        .windows
                        .insert(window.id.clone(), super::WindowChange::Full);
                }
            }
        }
        if changed && self.has_stacking_priority() {
            self.refresh_stacking_order();
        }
    }

    pub(super) fn toplevel_output(&self, surface: &ObjectId) -> Option<Output> {
        self.outputs
            .iter()
            .find(|output| output.trees.contains_key(surface))
            .map(|output| output.output.clone())
    }

    fn prepare_output_input(
        &mut self,
        identity: &WeakOutput,
        previous: OutputConfiguration,
        current: OutputConfiguration,
    ) {
        if previous.geometry_changed(current) {
            if self
                .move_drop
                .as_ref()
                .and_then(|drop| self.window(&drop.window))
                .and_then(|window| window.output.as_ref())
                .is_some_and(|output| output == identity)
            {
                self.move_drop = None;
            }
            self.cancel_output_touch(identity);
            if self.pointer_present && previous.bounds().contains(self.pointer.current_location()) {
                self.pointer_bounds_dirty = Some(identity.clone());
            }
        }
    }

    pub(super) fn clear_output_tree(&mut self, root: &ObjectId) {
        let mut changed = false;
        for output in self.outputs.iter_mut() {
            if let Some(tree) = output.trees.remove(root) {
                changed = true;
                for id in tree.keys() {
                    if let Some(surface) = self.surfaces.get(id) {
                        output.output.leave(surface);
                    }
                }
            }
        }
        if changed {
            self.refresh_managed_toplevel(root);
        }
    }

    pub(super) fn retire_output_surface(&mut self, surface: &WlSurface) {
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        for output in self.outputs.iter_mut() {
            with_surface_tree_downward(
                surface,
                (),
                |_, _, _| TraversalAction::DoChildren(()),
                |surface, _, _| {
                    output.output.leave(surface);
                    if let Some(tree) = output.trees.get_mut(&root.id()) {
                        tree.remove(&surface.id());
                    }
                },
                |_, _, _| true,
            );
        }
        if root == *surface {
            self.clear_output_tree(&root.id());
        } else {
            self.refresh_output_tree(&root);
        }
    }

    pub(super) fn refresh_cursor_output(&mut self) {
        if !std::mem::take(&mut self.cursor_output_dirty) {
            return;
        }
        // Reconcile the stored surface even when an operation now hides it.
        if let CursorImage::Surface { surface, .. } = &self.cursor
            && let Some(surface) = self.surfaces.get(surface).cloned()
        {
            self.refresh_output_tree(&surface);
        }
    }

    pub(super) fn refresh_output_tree(&mut self, surface: &WlSurface) {
        if self.outputs.is_empty() {
            return;
        }
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        let root_id = root.id();
        let window = self.windows.get(&root_id);
        // Windows and their popups are clipped to the output that owns their
        // scene branch, even if the animated geometry reaches another output.
        let owner_output = window.and_then(|window| window.output.clone()).or_else(|| {
            let owner = self.popups.get(&root_id)?.owner.as_ref()?;
            Some(self.scene_owner_output(owner)?.output.clone())
        });
        let window = window
            .filter(|window| window.mapped && !window.is_minimized() && window.location.is_some());
        let scale = window.map_or_else(|| 1.0.into(), super::Window::content_scale);
        let clip = window
            .filter(|window| window.clips_content_to_displayed_size())
            .and_then(super::Window::appearance_rect);
        let origin = window
            .map(|window| window.surface_origin())
            .or_else(|| self.lock_surface_origin(&root))
            .or_else(|| self.layer_origin(&root_id))
            .or_else(|| self.popup_root_origin(&root_id))
            .or_else(|| self.input_popup_origin(&root_id))
            .or_else(|| self.drag_icon_origin(&root_id))
            .or_else(|| self.x11_override_redirect_origin(&root_id))
            .or_else(|| {
                self.tablets
                    .surface_cursors()
                    .find_map(|(surface, origin)| (*surface == root_id).then_some(origin))
            })
            .or_else(|| match self.cursor_image() {
                CursorImage::Surface { surface, hotspot }
                    if *surface == root_id && self.pointer_present =>
                {
                    Some(self.pointer.current_location() - *hotspot)
                }
                _ => None,
            });
        let mut visibility_changed = false;
        for output in self.outputs.iter_mut() {
            // Reuse the membership index. Marks reconcile detached children without
            // allocating a new set or scanning unrelated windows on pointer motion.
            let mut tree = output.trees.remove(&root_id).unwrap_or_default();
            let was_visible = !tree.is_empty();
            tree.values_mut().for_each(|seen| *seen = false);
            if let Some(origin) = origin
                && owner_output
                    .as_ref()
                    .is_none_or(|owner| owner == &output.output)
                && let Some(bounds) = clip.map_or_else(
                    || Some(output.configuration.bounds()),
                    |clip| output.configuration.bounds().intersection(clip),
                )
            {
                with_surface_tree_downward(
                    &root,
                    origin,
                    |surface, states, origin| {
                        if !surface.alive() {
                            return TraversalAction::SkipChildren;
                        }
                        let view = states
                            .data_map
                            .get::<RendererSurfaceStateUserData>()
                            .and_then(|data| data.lock().unwrap().view());
                        match view {
                            Some(view) => TraversalAction::DoChildren(
                                *origin + view.offset.to_f64().upscale(scale),
                            ),
                            None => TraversalAction::SkipChildren,
                        }
                    },
                    |surface, states, origin| {
                        if !surface.alive() {
                            return;
                        }
                        let Some(view) = states
                            .data_map
                            .get::<RendererSurfaceStateUserData>()
                            .and_then(|data| data.lock().unwrap().view())
                        else {
                            return;
                        };
                        let area = Rectangle::new(
                            *origin + view.offset.to_f64().upscale(scale),
                            view.dst.to_f64().upscale(scale),
                        );
                        if bounds.overlaps(area) && tree.insert(surface.id(), true).is_none() {
                            output.output.enter(surface);
                        }
                    },
                    |_, _, _| true,
                );
            }
            tree.retain(|id, seen| {
                if !*seen && let Some(surface) = self.surfaces.get(id) {
                    output.output.leave(surface);
                }
                *seen
            });
            let visible = !tree.is_empty();
            if visible {
                output.trees.insert(root_id.clone(), tree);
            }
            visibility_changed |= visible != was_visible;
        }
        if visibility_changed {
            self.refresh_managed_toplevel(&root_id);
        }
    }
}

impl OutputHandler for State {
    fn output_bound(
        &mut self,
        _: Output,
        output: smithay::reexports::wayland_server::protocol::wl_output::WlOutput,
    ) {
        self.workspaces.mark_dirty();
        if output
            .client()
            .is_some_and(|client| super::ClientState::is_unrestricted(&client))
        {
            self.refresh_managed_outputs();
        }
    }
}

impl State {
    pub(super) fn configure_output_effective(
        &mut self,
        identity: &smithay::output::WeakOutput,
        configuration: OutputConfiguration,
    ) -> bool {
        let changed = self.stage_output_configuration(identity, configuration);
        if changed {
            self.refresh_output_configuration();
        }
        changed
    }

    pub(super) fn stage_output_configuration(
        &mut self,
        identity: &WeakOutput,
        configuration: OutputConfiguration,
    ) -> bool {
        let Some(previous) = self
            .outputs
            .get(identity)
            .map(|output| output.configuration)
        else {
            return false;
        };
        if previous == configuration {
            return false;
        }
        self.prepare_output_input(identity, previous, configuration);
        if previous.geometry_changed(configuration) {
            self.finish_output_motion(identity);
        }
        let output = self.outputs.get_mut(identity).unwrap();
        let mode = (previous.mode() != configuration.mode()).then(|| configuration.mode());
        if let Some(mode) = mode {
            if output.dynamic_mode {
                output.output.delete_mode(previous.mode());
                output.output.set_preferred(mode);
            } else {
                assert!(
                    output.output.modes().contains(&mode),
                    "selected mode must be advertised by the connector"
                );
            }
        }
        output.output.change_current_state(
            mode,
            (previous.transform != configuration.transform).then_some(configuration.transform),
            (previous.scale != configuration.scale)
                .then_some(Scale::Fractional(configuration.scale)),
            (previous.location != configuration.location).then_some(configuration.location),
        );
        output.configuration = configuration;
        output.invalidate_frames();
        true
    }

    pub(super) fn refresh_output_configuration(&mut self) {
        self.cancel_screenshot();
        self.observe_output();
        self.arrange_layers();
        self.configure_lock_surface();
        self.refresh_output_preferences();
        self.sync_xwayland_scale();
        self.reconfigure_window_modes();
        self.refresh_dmabuf_scanout_feedback();
        self.refresh_all_popups();
        self.refresh_input_popup();
        // Reconfiguration affects every tree; ordinary input only revisits its affected tree.
        let roots: Vec<_> = self
            .windows
            .values()
            .map(|window| window.surface().clone())
            .collect();
        for root in roots {
            self.refresh_output_tree(&root);
        }
        self.cursor_output_dirty = true;
        self.refresh_cursor_output();
        self.refresh_drag_icon_output();
        self.refresh_pointer(smithay::backend::input::InputTime::now());
        self.output_update = true;
        self.placement_update = true;
        self.refresh_managed_outputs();
        self.refresh_window_suspensions();
        self.refresh_output_captures();
        self.refresh_output_management();
    }
}
