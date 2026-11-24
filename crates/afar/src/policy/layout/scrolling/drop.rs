use super::*;
use afar_core::wayland::WindowMove;
use smithay::utils::Point;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Target {
    Column(WindowMapping, afar_control::HorizontalDirection),
    Row(WindowMapping, bool),
}

impl Target {
    fn anchor(&self) -> &WindowMapping {
        match self {
            Self::Column(anchor, _) | Self::Row(anchor, _) => anchor,
        }
    }
}

pub(super) struct Preview {
    source: WindowMapping,
    serial: smithay::utils::Serial,
    target: Target,
    location: Point<f64, Logical>,
    geometry: Option<Rectangle<i32, Logical>>,
}

struct Saved {
    columns: Vec<Column>,
    heights: HashMap<WindowMapping, i32>,
    centered: Option<Centered>,
}

fn displayed_slot(window: &Window) -> Option<Rectangle<f64, Logical>> {
    let mut slot = window.tiled_geometry()?.to_f64();
    slot.loc += window.displayed_location()? - window.location()?.to_f64();
    slot.size = window.displayed_size()?;
    Some(slot)
}

impl Scrolling {
    fn target_at(
        &self,
        server: &WaylandServer,
        layout: Layout,
        movement: &WindowMove,
    ) -> Option<Target> {
        let area = layout.area(self.view(server).work_area()?)?.to_f64();
        let output = self.view(server).output_area()?.to_f64();
        let delta = movement.location - movement.start;
        if !output.contains(movement.location)
            || movement.location.y < area.loc.y
            || movement.location.y >= area.loc.y + area.size.h
            || delta.x.abs().max(delta.y.abs()) < 8.
        {
            return None;
        }
        // Horizontal padding remains a usable insertion edge while dragging.
        let location = Point::from((
            movement
                .location
                .x
                .clamp(area.loc.x, area.loc.x + area.size.w),
            movement.location.y,
        ));
        let source = server.window(&movement.window)?;
        if source.mapping().as_ref() != Some(&movement.mapping())
            || source.parent().is_some()
            || source.is_minimized()
            || source.mode() != WindowMode::Normal
            || source.is_changing_mode()
        {
            return None;
        }
        if displayed_slot(source)?.contains(location) {
            return None;
        }
        let (window, rect) = self
            .columns
            .iter()
            .flat_map(|column| &column.members)
            .filter(|mapping| mapping.id() != &movement.window)
            .filter_map(|mapping| server.window(mapping.id()))
            .filter(|window| {
                !window.is_minimized()
                    && window.mode() == WindowMode::Normal
                    && !window.is_changing_mode()
                    && !window.has_floating_override()
            })
            .filter_map(|window| displayed_slot(window).map(|rect| (window, rect)))
            .min_by(|(_, a), (_, b)| {
                let distance = |rect: &Rectangle<f64, Logical>| {
                    let dx = location.x - location.x.clamp(rect.loc.x, rect.loc.x + rect.size.w);
                    let dy = location.y - location.y.clamp(rect.loc.y, rect.loc.y + rect.size.h);
                    dx * dx + dy * dy
                };
                distance(a).total_cmp(&distance(b))
            })?;
        let edge = (rect.size.w / 4.).min(48.);
        let anchor = window.mapping().unwrap();
        Some(if location.x < rect.loc.x + edge {
            Target::Column(anchor, afar_control::HorizontalDirection::Left)
        } else if location.x >= rect.loc.x + rect.size.w - edge {
            Target::Column(anchor, afar_control::HorizontalDirection::Right)
        } else {
            Target::Row(anchor, location.y >= rect.loc.y + rect.size.h / 2.)
        })
    }

    fn stage_drop(
        &mut self,
        server: &WaylandServer,
        source: &WindowMapping,
        target: &Target,
    ) -> Result<Saved, LayoutError> {
        for mapping in [source, target.anchor()] {
            let window = server
                .window(mapping.id())
                .filter(|window| window.mapping().as_ref() == Some(mapping))
                .ok_or(OperationError::StaleTarget)?;
            if window.tiled_geometry().is_none()
                || window.parent().is_some()
                || window.is_minimized()
            {
                return Err(OperationError::BlockedTarget.into());
            }
        }
        let (from, row) = self
            .position(source.id())
            .ok_or(OperationError::Unsupported)?;
        let (to, _) = self
            .position(target.anchor().id())
            .ok_or(OperationError::Unsupported)?;
        self.normal_column(server, from)?;
        self.normal_column(server, to)?;
        if matches!(target, Target::Row(..)) && !self.accepts_tab_member(server, to, source.id()) {
            return Err(OperationError::Unsupported.into());
        }
        let saved = Saved {
            columns: self.columns.clone(),
            heights: self.heights.clone(),
            centered: self.centered,
        };
        self.centered = None;
        match target {
            Target::Column(anchor, side) => {
                let column = if self.columns[from].members.len() == 1 {
                    self.columns.remove(from)
                } else {
                    self.columns[from].members.remove(row);
                    if let Some(collection) = &mut self.columns[from].collection {
                        collection.forget(source);
                    }
                    self.heights.remove(source);
                    let mut next = self.new_column(vec![source.clone()], self.columns[from].width);
                    next.full_width = self.columns[from].full_width;
                    next
                };
                let (to, _) = self.position(anchor.id()).unwrap();
                self.columns.insert(
                    to + usize::from(*side == afar_control::HorizontalDirection::Right),
                    column,
                );
            }
            Target::Row(anchor, below) => {
                self.columns[from].members.remove(row);
                if from != to {
                    if let Some(collection) = &mut self.columns[from].collection {
                        collection.forget(source);
                    }
                    self.heights.remove(source);
                }
                let (to, row) = self.position(anchor.id()).unwrap();
                self.columns[to]
                    .members
                    .insert(row + usize::from(*below), source.clone());
            }
        }
        self.prune_columns();
        Ok(saved)
    }

    fn restore_drop(&mut self, saved: Saved) {
        self.columns = saved.columns;
        self.heights = saved.heights;
        self.centered = saved.centered;
    }

    pub(in super::super) fn update_drop_preview(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        force: bool,
    ) -> bool {
        let Some(sample) = server.window_pointer_move() else {
            // A release callback precedes the owner's placement pass.
            if force {
                self.drop_preview = None;
            }
            return server.set_window_move_preview(None);
        };
        if force {
            self.refresh(server);
        }
        let candidate = self.target_at(server, layout, &sample);
        let Some(target) = candidate else {
            self.drop_preview = None;
            return server.set_window_move_preview(None);
        };
        let source = sample.mapping();
        if !force
            && let Some(previous) = &mut self.drop_preview
            && previous.source == source
            && previous.serial == sample.serial
            && previous.target == target
        {
            previous.location = sample.location;
            return server
                .set_window_move_preview(previous.geometry.map(|geometry| (&source, geometry)));
        }
        // A new discrete insertion target gets one speculative plan. Pixel motion
        // within that target reuses the result and never clones layout state.
        let planned = self.stage_drop(server, &source, &target).and_then(|saved| {
            let focused = self.focused_mapping(server);
            let result = self.project(
                &self.view(server),
                layout,
                focused.as_ref().map(WindowMapping::id),
                None,
            );
            self.restore_drop(saved);
            let plan = result?;
            if plan.waiting {
                return Err(OperationError::Busy.into());
            }
            Ok(plan
                .placements
                .into_iter()
                .find_map(|placement| match placement {
                    WindowPlacement::Scrolling {
                        target, geometry, ..
                    } if target == source => Some(geometry),
                    _ => None,
                }))
        });
        let geometry = match planned {
            Ok(geometry) => geometry,
            Err(
                LayoutError::ConstraintConflict
                | LayoutError::Operation(
                    OperationError::Busy
                    | OperationError::StaleTarget
                    | OperationError::Unsupported
                    | OperationError::BlockedTarget,
                ),
            ) => None,
            Err(error) => panic!("Invalid scrolling drop preview: {error}"),
        };
        let changed = server.set_window_move_preview(geometry.map(|geometry| (&source, geometry)));
        self.drop_preview = Some(Preview {
            source,
            serial: sample.serial,
            target,
            location: sample.location,
            geometry,
        });
        changed
    }

    pub(in super::super) fn drop_window(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        movement: &WindowMove,
    ) -> Result<OperationOutcome, LayoutError> {
        let pan = self.pan.take();
        let result = self.apply_drop(server, layout, movement);
        if !matches!(
            result,
            Ok(OperationOutcome::Applied | OperationOutcome::Accepted)
        ) {
            self.pan = pan;
            self.restore_pan();
        }
        result
    }

    fn apply_drop(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        movement: &WindowMove,
    ) -> Result<OperationOutcome, LayoutError> {
        self.admit(server, &movement.window)?;
        self.refresh(server);
        let target = self
            .drop_preview
            .take()
            .filter(|preview| {
                preview.source == movement.mapping()
                    && preview.serial == movement.serial
                    && preview.location == movement.location
            })
            .map(|preview| preview.target)
            .or_else(|| self.target_at(server, layout, movement));
        let Some(target) = target else {
            return Ok(OperationOutcome::Unchanged);
        };
        let saved = self.stage_drop(server, &movement.mapping(), &target)?;
        match self.apply(server, layout, None, None, true) {
            Ok(applied) => Ok(applied.outcome),
            Err(error) => {
                self.restore_drop(saved);
                match error {
                    LayoutError::DuplicateWindow
                    | LayoutError::InvalidSize
                    | LayoutError::Operation(OperationError::Failed) => {
                        panic!("Invalid scrolling drop proposal: {error}")
                    }
                    _ => Err(error),
                }
            }
        }
    }
}
