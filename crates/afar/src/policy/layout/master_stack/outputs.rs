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
}
