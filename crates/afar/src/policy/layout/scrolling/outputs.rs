use super::*;
use crate::policy::edge_scroll::EdgeScroll;
use afar_core::wayland::{OutputLayoutId, SpaceId};

#[derive(Default)]
pub(in super::super) struct Scrollings {
    outputs: HashMap<(SpaceId, OutputLayoutId), Scrolling>,
    pub(in crate::policy) tabbed_rules: std::rc::Rc<[(crate::config::WindowMatch, bool)]>,
}

fn window_key(server: &WaylandServer, id: &WindowId) -> Option<(SpaceId, OutputLayoutId)> {
    let window = server.window(id)?;
    let output = window.output_identity()?;
    Some((window.space(), server.output_layout_id(&output)?))
}

impl Scrollings {
    fn synchronize(&mut self, server: &WaylandServer) {
        self.outputs.retain(|(space, id), state| {
            if server.space(*space).is_none() {
                return false;
            }
            if server.output_layout_id(&state.output).as_ref() == Some(id) {
                return true;
            }
            let replacement = server.outputs().find_map(|(output, _)| {
                let identity = output.downgrade();
                (server.output_layout_id(&identity).as_ref() == Some(id)).then_some(identity)
            });
            if let Some(output) = replacement {
                state.output = output;
                true
            } else {
                false
            }
        });
        let active_space = server.active_space();
        for (output, _) in server.outputs() {
            let identity = output.downgrade();
            let id = server.output_layout_id(&identity).unwrap();
            self.outputs
                .entry((active_space, id))
                .or_insert_with(|| Scrolling::new(active_space, identity))
                .tabbed_rules = self.tabbed_rules.clone();
        }
    }

    fn state(
        &mut self,
        server: &WaylandServer,
        target: &WindowId,
    ) -> Result<&mut Scrolling, OperationError> {
        self.synchronize(server);
        if let Some(key) = window_key(server, target) {
            return Ok(self.outputs.get_mut(&key).unwrap());
        }
        Err(if server.session_locked() {
            OperationError::Locked
        } else if !server.input_active() {
            OperationError::Inactive
        } else if server
            .window(target)
            .is_none_or(|window| !window.is_mapped())
        {
            OperationError::StaleTarget
        } else {
            OperationError::NoOutput
        })
    }

    pub(in super::super) fn apply(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        request: Option<(&WindowId, Option<Rectangle<i32, Logical>>)>,
        strict: bool,
    ) -> Result<Applied, LayoutError> {
        if let Some((target, _)) = request {
            return self
                .state(server, target)?
                .apply(server, layout, request, None, strict);
        }
        if server.session_locked() {
            return Err(OperationError::Locked.into());
        }
        if server.window_interacting() || server.pointer_grabbed() || server.touch_grabbed() {
            return Err(OperationError::Busy.into());
        }
        self.synchronize(server);
        let active_space = server.active_space();
        let mut plans = Vec::new();
        let mut waiting = false;
        for (key @ (space, _), state) in &mut self.outputs {
            if *space != active_space {
                continue;
            }
            let plan = state.prepare(server, layout, None, strict)?;
            waiting |= plan.waiting;
            plans.push((key.clone(), plan));
        }
        if strict && waiting {
            return Err(OperationError::Busy.into());
        }
        let outcome = server.arrange_windows(|_| {
            plans
                .iter_mut()
                .flat_map(|(_, plan)| std::mem::take(&mut plan.placements))
                .collect()
        })?;
        for (key, plan) in plans {
            self.outputs
                .get_mut(&key)
                .unwrap()
                .committed(server, layout, plan, outcome);
        }
        Ok(Applied { outcome, waiting })
    }

    pub(in super::super) fn operation(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        presets: &[f64],
        source: &WindowId,
        operation: LayoutOperation,
    ) -> Result<OperationOutcome, LayoutError> {
        self.state(server, source)?
            .operation(server, layout, presets, source, operation)
    }

    pub(in super::super) fn focus_target(
        &mut self,
        server: &WaylandServer,
        source: &WindowId,
        direction: Direction,
    ) -> Option<WindowId> {
        self.state(server, source)
            .ok()?
            .focus_target(server, source, direction)
    }

    pub(in super::super) fn focus_changed(&self, server: &WaylandServer) -> bool {
        server
            .keyboard_focus()
            .and_then(|id| window_key(server, id))
            .and_then(|key| self.outputs.get(&key))
            .is_some_and(|state| state.focus_changed(server))
    }

    pub(in super::super) fn swap(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        source: &WindowId,
        target: &WindowId,
    ) -> bool {
        if window_key(server, source) != window_key(server, target) {
            return false;
        }
        self.state(server, source)
            .is_ok_and(|state| state.swap(server, layout, source, target))
    }

    pub(in super::super) fn resize_by(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        target: &WindowId,
        delta: smithay::utils::Point<i32, Logical>,
    ) -> Result<OperationOutcome, OperationError> {
        self.state(server, target)?
            .resize_by(server, layout, target, delta)
    }

    pub(in super::super) fn update_resize(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
    ) -> bool {
        let Some(event) = server.take_window_layout_resize() else {
            return false;
        };
        let target = event.target.id().clone();
        self.state(server, &target)
            .is_ok_and(|state| state.update_resize(server, layout, event))
    }

    pub(in super::super) fn initialize_widths(
        &mut self,
        server: &WaylandServer,
        widths: &[(WindowMapping, f64)],
    ) {
        if widths.is_empty() {
            return;
        }
        self.synchronize(server);
        for (mapping, _) in widths {
            if let Some(window) = server
                .mapped_windows()
                .find(|window| window.mapping().as_ref() == Some(mapping))
                && let Some(output) = window.output_identity()
                && let Some(id) = server.output_layout_id(&output)
                && server.space(window.space()).is_some()
            {
                let space = window.space();
                self.outputs
                    .entry((space, id))
                    .or_insert_with(|| Scrolling::new(space, output))
                    .tabbed_rules = self.tabbed_rules.clone();
            }
        }
        for state in self.outputs.values_mut() {
            state.initialize_widths(server, widths);
        }
    }

    pub(in super::super) fn clear_center(&mut self) {
        for state in self.outputs.values_mut() {
            state.clear_center();
        }
    }

    pub(in super::super) fn restore_pan(&mut self) -> bool {
        let mut changed = false;
        for state in self.outputs.values_mut() {
            changed |= state.restore_pan();
        }
        changed
    }

    pub(in super::super) fn update_edge_scroll(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        timer: &mut EdgeScroll,
    ) -> std::io::Result<bool> {
        self.synchronize(server);
        let active_move = server
            .window_pointer_move()
            .and_then(|sample| window_key(server, &sample.window));
        let active_drag = if active_move.is_none() {
            server.pointer_data_drag().and_then(|(location, generation)| {
                let output = server
                    .outputs()
                    .find(|(_, config)| config.bounds().contains(location))
                    .map(|(output, _)| output.downgrade())?;
                let id = server.output_layout_id(&output)?;
                Some(((server.active_space(), id), location, generation))
            })
        } else {
            None
        };
        let mut changed = false;
        for (key, state) in &mut self.outputs {
            if Some(key) != active_move.as_ref() {
                changed |= state.restore_pan();
            }
        }
        if let Some(active) = active_move {
            changed |= self
                .outputs
                .get_mut(&active)
                .unwrap()
                .update_edge_scroll(server, layout, timer)?;
        } else if let Some((active, location, generation)) = active_drag {
            changed |= self
                .outputs
                .get_mut(&active)
                .unwrap()
                .update_drag_edge_scroll(server, layout, timer, location, generation)?;
        } else {
            timer.step(None)?;
        }
        Ok(changed)
    }

    pub(in super::super) fn step_drag(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        direction: crate::commands::Direction,
    ) -> bool {
        let Some((location, _)) = server.pointer_data_drag() else {
            return false;
        };
        self.synchronize(server);
        let output = server
            .outputs()
            .find(|(_, config)| config.bounds().contains(location))
            .map(|(output, _)| output.downgrade())
            .or_else(|| {
                server
                    .outputs()
                    .next()
                    .map(|(output, _)| output.downgrade())
            });
        let Some(id) = output.as_ref().and_then(|out| server.output_layout_id(out)) else {
            return false;
        };
        self.outputs
            .get_mut(&(server.active_space(), id))
            .is_some_and(|state| state.step_drag(server, layout, direction))
    }

    pub(in super::super) fn update_drop_preview(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        force: bool,
    ) -> bool {
        self.synchronize(server);
        let active = server
            .window_pointer_move()
            .and_then(|sample| window_key(server, &sample.window));
        for (key, state) in &mut self.outputs {
            if Some(key) != active.as_ref() {
                state.drop_preview = None;
            }
        }
        if let Some(active) = active {
            self.outputs
                .get_mut(&active)
                .unwrap()
                .update_drop_preview(server, layout, force)
        } else {
            server.set_window_move_preview(None)
        }
    }

    pub(in super::super) fn drop_window(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        movement: &afar_core::wayland::WindowMove,
    ) -> Result<OperationOutcome, LayoutError> {
        self.state(server, &movement.window)?
            .drop_window(server, layout, movement)
    }

    pub(in super::super) fn initial_configure_size(
        &self,
        server: &WaylandServer,
        layout: Layout,
        window: &Window,
        output: &WeakOutput,
        column_width: Option<f64>,
    ) -> Option<Size<i32, Logical>> {
        let work_area = server.layout_view().for_output(output)?.work_area()?;
        let area = layout.area(work_area)?;
        let ratio = column_width.unwrap_or(layout.column_width);
        let width = ColumnWidth::Proportion(ratio).resolve(area.size.w, layout.column_gap);
        let constrained = window
            .size_constraints()
            .constrain((width, area.size.h).into());
        (constrained.w > 0 && constrained.h > 0).then_some(constrained)
    }
}
