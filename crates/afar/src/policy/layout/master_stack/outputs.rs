use super::*;
use afar_core::wayland::{OutputLayoutId, SpaceId};

#[derive(Default)]
pub(in super::super) struct MasterStacks {
    outputs: HashMap<(SpaceId, OutputLayoutId), MasterStack>,
}

fn window_key(server: &WaylandServer, id: &WindowId) -> Option<(SpaceId, OutputLayoutId)> {
    let window = server.window(id)?;
    let output = window.output_identity()?;
    Some((window.space(), server.output_layout_id(&output)?))
}

impl MasterStacks {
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
                .or_insert_with(|| MasterStack::new(active_space, identity));
        }
    }

    fn state(
        &mut self,
        server: &WaylandServer,
        target: &WindowId,
    ) -> Result<&mut MasterStack, OperationError> {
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
        strict: bool,
    ) -> Progress {
        if server.session_locked()
            || server.window_interacting()
            || server.pointer_grabbed()
            || server.touch_grabbed()
        {
            return Progress::Input;
        }
        self.synchronize(server);
        let active_space = server.active_space();
        let mut projections = Vec::new();
        let mut waiting = false;
        for ((space, _), state) in &mut self.outputs {
            if *space != active_space {
                continue;
            }
            let projection = state.prepare(server, layout);
            waiting |= projection.waiting;
            projections.push(projection);
        }
        if strict && waiting {
            return Progress::Commit;
        }
        let result = server.arrange_windows(|_| {
            projections
                .iter_mut()
                .flat_map(|projection| std::mem::take(&mut projection.placements))
                .collect()
        });
        match result {
            Ok(outcome) => {
                for projection in projections {
                    if outcome != OperationOutcome::Unchanged && projection.no_area {
                        log::warn!(
                            "No layout area remains after padding; windows retained as floating"
                        );
                    }
                    for mapping in projection.conflicts {
                        log::warn!(
                            "Window w{mapping} cannot fit the master-stack arrangement; retained as floating"
                        );
                    }
                }
                if waiting {
                    Progress::Commit
                } else {
                    for ((space, _), state) in &mut self.outputs {
                        if *space == active_space {
                            state.adjustments.configuration_applied(layout);
                        }
                    }
                    Progress::Applied
                }
            }
            Err(LayoutError::Operation(OperationError::Busy | OperationError::Locked)) => {
                Progress::Input
            }
            Err(error) => panic!("Invalid built-in layout proposal: {error}"),
        }
    }

    pub(in super::super) fn operation(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        source: &WindowId,
        operation: LayoutOperation,
    ) -> Result<OperationOutcome, LayoutError> {
        self.state(server, source)?
            .operation(server, layout, source, operation)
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

    pub(in super::super) fn set_floating(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        target: &WindowId,
        geometry: Option<Rectangle<i32, Logical>>,
    ) -> Result<OperationOutcome, LayoutError> {
        self.state(server, target)?
            .set_floating(server, layout, target, geometry)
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
        let Some(resize) = server.take_window_layout_resize() else {
            return false;
        };
        let target = resize.target.id().clone();
        self.state(server, &target)
            .is_ok_and(|state| state.update_resize(server, layout, resize))
    }

    pub(in super::super) fn initial_configure_size(
        &self,
        server: &WaylandServer,
        layout: Layout,
        window: &Window,
        space: Option<SpaceId>,
        output: &WeakOutput,
        extra_pending: usize,
    ) -> Option<smithay::utils::Size<i32, Logical>> {
        let work_area = server.layout_view().for_output(output)?.work_area()?;
        let area = layout.area(work_area)?;
        let output_id = server.output_layout_id(output);
        let state = space.zip(output_id).and_then(|key| self.outputs.get(&key));
        let effective = state.map_or(layout, |state| state.adjustments.effective(layout));
        let empty_weights = HashMap::new();
        let weights = state.map_or(&empty_weights, |state| &state.adjustments.weights);
        let existing_weights: Vec<f64> = if let Some(view) = space
            .and_then(|space| server.layout_view().for_space(space))
            .and_then(|view| view.for_output(output))
        {
            let mut existing: Vec<_> = view
                .windows()
                .filter(|w| {
                    w.location().is_some()
                        && w.parent().is_none()
                        && !w.is_minimized()
                        && !w.has_floating_override()
                        && !w.is_constraint_floating()
                })
                .collect();
            if let Some(state) = state {
                let ranks: HashMap<_, _> = state
                    .order
                    .iter()
                    .enumerate()
                    .map(|(index, mapping)| (mapping.id(), index))
                    .collect();
                existing.sort_by_key(|w| ranks.get(w.id()).copied().unwrap_or(usize::MAX));
            }
            existing
                .into_iter()
                .map(|w| {
                    w.mapping()
                        .and_then(|mapping| weights.get(&mapping).copied())
                        .unwrap_or(1.)
                })
                .collect()
        } else {
            Vec::new()
        };
        let total = existing_weights.len() + extra_pending + 1;
        let slot_size = if total == 1 {
            area.size
        } else {
            let rows = i64::try_from(total - 1).ok()?;
            let gap = i64::from(effective.gap);
            let width = i64::from(area.size.w) - gap;
            let height = i64::from(area.size.h) - gap.checked_mul(rows - 1)?;
            if width < 2 || height < rows {
                return None;
            }
            let master =
                ((width as f64 * effective.master_ratio).floor() as i64).clamp(1, width - 1);
            let mut row_weights: Vec<f64> = existing_weights.into_iter().skip(1).collect();
            row_weights.resize(total - 1, 1.);
            let sum: f64 = row_weights.iter().sum();
            let equal = row_weights.iter().all(|weight| *weight == row_weights[0]);
            let mut remaining = height;
            let mut last_height = height;
            for row in 0..rows {
                let size = if equal {
                    height / rows + i64::from(row < height % rows)
                } else if row == rows - 1 {
                    remaining
                } else {
                    ((height as f64 * row_weights[row as usize] / sum).round() as i64)
                        .clamp(1, remaining - (rows - row - 1))
                };
                remaining -= size;
                last_height = size;
            }
            smithay::utils::Size::from(((width - master) as i32, i32::try_from(last_height).ok()?))
        };
        (window.size_constraints().constrain(slot_size) == slot_size).then_some(slot_size)
    }
}
