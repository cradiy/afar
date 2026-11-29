use std::collections::HashSet;

use afar_control::HorizontalDirection;

use super::*;

impl Scrolling {
    pub(in super::super) fn initialize_widths(
        &mut self,
        server: &WaylandServer,
        widths: &[(WindowMapping, f64)],
    ) {
        if widths.is_empty() {
            return;
        }
        self.refresh(server);
        for (mapping, width) in widths {
            if !server
                .window(mapping.id())
                .is_some_and(|window| self.owns(window))
            {
                continue;
            }
            let (column, _) = self.position(mapping.id()).unwrap();
            let origin = self.columns[column]
                .collection
                .as_ref()
                .and_then(|collection| collection.origin_column(mapping))
                .and_then(|id| self.columns.iter().position(|entry| entry.id == id));
            self.columns[origin.unwrap_or(column)].width = Some(ColumnWidth::Proportion(*width));
        }
    }

    pub(super) fn refresh(&mut self, server: &WaylandServer) {
        let output = self.output.clone();
        let live = |mapping: &WindowMapping| {
            server.window(mapping.id()).is_some_and(|window| {
                window.output_identity().as_ref() == Some(&output)
                    && window.mapping().as_ref() == Some(mapping)
                    && window.parent().is_none()
            })
        };
        for column in &mut self.columns {
            column.members.retain(live);
            if let Some(collection) = &mut column.collection {
                collection.retain(live);
            }
            if column
                .focused
                .as_ref()
                .is_some_and(|mapping| !column.members.contains(mapping))
            {
                column.focused = None;
            }
        }
        self.retire_changed_tab_members(server);
        self.pending_tab_identity.retain(live);
        self.resolve_tab_arrivals(server);
        self.prune_columns();
        self.heights.retain(|mapping, _| live(mapping));
        self.returns.retain(|mapping, _| live(mapping));
        let mut restored: Vec<_> = self
            .returns
            .keys()
            .filter(|mapping| {
                server.window(mapping.id()).is_some_and(|window| {
                    window.mode() == WindowMode::Normal && !window.is_changing_mode()
                })
            })
            .cloned()
            .collect();
        restored.sort_by_key(|mapping| {
            let slot = &self.returns[mapping];
            (slot.column, slot.row)
        });
        for mapping in restored {
            let slot = self.returns.remove(&mapping).unwrap();
            if let Some(destination) = self
                .columns
                .iter()
                .position(|column| column.id == slot.column)
            {
                let (source, row) = self.position(mapping.id()).unwrap();
                if source != destination {
                    self.columns[source].members.remove(row);
                    let members = &mut self.columns[destination].members;
                    let row = slot
                        .after
                        .as_ref()
                        .and_then(|next| members.iter().position(|member| member == next))
                        .or_else(|| {
                            slot.before
                                .as_ref()
                                .and_then(|previous| {
                                    members.iter().position(|member| member == previous)
                                })
                                .map(|row| row + 1)
                        })
                        .unwrap_or(slot.row.min(members.len()));
                    members.insert(row, mapping);
                }
            }
        }
        self.prune_columns();
        // A constrained member gets its own movable column, with a return slot
        // tied to the original column identity rather than a reusable row index.
        let mut index = 0;
        while index < self.columns.len() {
            let detached: Vec<_> = if self.columns[index].members.len() > 1 {
                self.columns[index]
                    .members
                    .iter()
                    .enumerate()
                    .filter(|(_, mapping)| {
                        server.window(mapping.id()).is_some_and(|window| {
                            window.mode() != WindowMode::Normal
                                && !window.is_changing_mode()
                                && window.tiled_geometry().is_some()
                                && !window.has_floating_override()
                        })
                    })
                    .map(|(row, mapping)| {
                        (
                            row,
                            mapping.clone(),
                            ReturnSlot {
                                column: self.columns[index].id,
                                row,
                                before: row
                                    .checked_sub(1)
                                    .and_then(|row| self.columns[index].members.get(row))
                                    .cloned(),
                                after: self.columns[index].members.get(row + 1).cloned(),
                                size: server
                                    .window(mapping.id())
                                    .unwrap()
                                    .tiled_geometry()
                                    .unwrap()
                                    .size,
                            },
                        )
                    })
                    .collect()
            } else {
                Vec::new()
            };
            for (row, mapping, slot) in detached.iter().rev() {
                self.columns[index].members.remove(*row);
                self.returns.insert(mapping.clone(), slot.clone());
            }
            for (offset, (_, mapping, slot)) in detached.into_iter().enumerate() {
                let column = self.new_column(vec![mapping], Some(ColumnWidth::Fixed(slot.size.w)));
                self.columns.insert(index + 1 + offset, column);
            }
            index += 1;
        }
        self.prune_columns();
        let mut present: HashSet<_> = self
            .columns
            .iter()
            .flat_map(|column| &column.members)
            .cloned()
            .collect();
        let mut insertion = None;
        for window in server.mapped_windows().filter(|window| {
            window.output_identity().as_ref() == Some(&output) && window.parent().is_none()
        }) {
            let mapping = window.mapping().unwrap();
            if present.insert(mapping.clone()) {
                let index = insertion.unwrap_or_else(|| self.insertion_position(server));
                let column = self.new_column(vec![mapping], None);
                self.columns.insert(index, column);
                self.admit_tab_arrival(window, index, 0);
                insertion = Some(index + 1);
            }
        }
    }

    fn insertion_position(&self, server: &WaylandServer) -> usize {
        let focused = self.focused_mapping(server);
        let Some(mut window) = focused
            .as_ref()
            .and_then(|mapping| server.window(mapping.id()))
        else {
            return self.columns.len();
        };
        while let Some(parent) = window.parent() {
            window = server.window(parent).unwrap();
        }
        let Some((column, _)) = self.position(window.id()).filter(|(column, _)| {
            window.tiled_geometry().is_some()
                && self
                    .visible(server, *column)
                    .any(|member| member.id() == window.id())
        }) else {
            return self.columns.len();
        };
        // A delayed normal-mode buffer must not leave a new application next to
        // a temporary fullscreen/maximized column that is about to disappear.
        let destination = self
            .returns
            .get(&window.mapping().unwrap())
            .filter(|_| {
                server
                    .window_pending(window.id())
                    .is_some_and(|pending| pending.mode == WindowMode::Normal)
            })
            .map(|slot| {
                self.columns
                    .iter()
                    .position(|column| column.id == slot.column)
                    .unwrap()
            });
        destination.unwrap_or(column) + 1
    }

    pub(super) fn prune_columns(&mut self) {
        let returning: HashSet<_> = self
            .returns
            .values()
            .map(|slot| slot.column)
            .chain(
                self.columns
                    .iter()
                    .filter_map(|column| column.collection.as_ref())
                    .flat_map(|collection| collection.origin_columns()),
            )
            .collect();
        self.columns
            .retain(|column| !column.members.is_empty() || returning.contains(&column.id));
    }

    pub(super) fn new_column(
        &mut self,
        members: Vec<WindowMapping>,
        width: Option<ColumnWidth>,
    ) -> Column {
        self.next_column = self
            .next_column
            .checked_add(1)
            .expect("column identity exhausted");
        Column {
            id: self.next_column,
            members,
            width,
            full_width: false,
            height: None,
            focused: None,
            tabbed: None,
            collection: None,
        }
    }

    pub(super) fn position(&self, id: &WindowId) -> Option<(usize, usize)> {
        self.columns.iter().enumerate().find_map(|(column, entry)| {
            entry
                .members
                .iter()
                .position(|mapping| mapping.id() == id)
                .map(|row| (column, row))
        })
    }

    pub(super) fn visible<'a>(
        &'a self,
        server: &'a WaylandServer,
        column: usize,
    ) -> impl DoubleEndedIterator<Item = &'a WindowMapping> {
        self.columns[column].members.iter().filter(|mapping| {
            server.window(mapping.id()).is_some_and(|window| {
                !window.is_minimized()
                    && !window.has_floating_override()
                    && !window.is_constraint_floating()
                    && window.location().is_some()
            })
        })
    }

    fn adjacent(
        &self,
        server: &WaylandServer,
        source: usize,
        direction: HorizontalDirection,
    ) -> Option<usize> {
        self.columns
            .iter()
            .enumerate()
            .filter(|(index, _)| match direction {
                HorizontalDirection::Left => *index < source,
                HorizontalDirection::Right => *index > source,
            })
            .filter(|(index, _)| self.visible(server, *index).next().is_some())
            .min_by_key(|(index, _)| index.abs_diff(source))
            .map(|(index, _)| index)
    }

    pub(in super::super) fn focus_target(
        &mut self,
        server: &WaylandServer,
        source: &WindowId,
        direction: Direction,
    ) -> Option<WindowId> {
        self.refresh(server);
        let (column, _) = self.position(source)?;
        match direction {
            Direction::Left | Direction::Right => {
                let index = self.adjacent(
                    server,
                    column,
                    if matches!(direction, Direction::Left) {
                        HorizontalDirection::Left
                    } else {
                        HorizontalDirection::Right
                    },
                )?;
                let target = self.columns[index]
                    .focused
                    .as_ref()
                    .filter(|focused| {
                        self.visible(server, index)
                            .any(|mapping| mapping == *focused)
                    })
                    .or_else(|| self.visible(server, index).next())?;
                Some(target.id().clone())
            }
            Direction::Up => self
                .visible(server, column)
                .take_while(|mapping| mapping.id() != source)
                .last()
                .map(|mapping| mapping.id().clone()),
            Direction::Down => self
                .visible(server, column)
                .skip_while(|mapping| mapping.id() != source)
                .nth(1)
                .map(|mapping| mapping.id().clone()),
        }
    }

    pub(in super::super) fn operation(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        width_presets: &[f64],
        source: &WindowId,
        operation: LayoutOperation,
    ) -> Result<OperationOutcome, LayoutError> {
        self.admit(server, source)?;
        self.refresh(server);
        let (column, row) = self.position(source).ok_or(OperationError::Unsupported)?;
        let previous = self.columns.clone();
        let heights = self.heights.clone();
        let centered = self.centered;
        let mut strict = true;
        let mut swap_animation = None;
        match operation {
            LayoutOperation::Tabbed(enabled) => {
                let Some(enabled) = self.configure_tabs(server, column, source, enabled)? else {
                    return Ok(OperationOutcome::Unchanged);
                };
                strict = enabled;
            }
            LayoutOperation::CenterColumn => {
                self.normal_column(server, column)?;
                layout
                    .area(self.view(server).work_area().unwrap())
                    .ok_or(LayoutError::ConstraintConflict)?;
                self.centered = Some(Centered {
                    column: self.columns[column].id,
                    focus_column: self.focused_column(server),
                });
            }
            LayoutOperation::CycleWidth => {
                self.normal_column(server, column)?;
                let area = layout
                    .area(self.view(server).work_area().unwrap())
                    .ok_or(LayoutError::ConstraintConflict)?;
                let windows: Vec<_> = self
                    .visible(server, column)
                    .map(|mapping| server.window(mapping.id()).unwrap())
                    .collect();
                let strip = if self.is_tabbed(&self.columns[column], &windows) {
                    WindowTabGroup::WIDTH
                } else {
                    0
                };
                let current = self.sizes(&self.columns[column], &windows, layout, area.size)?[0]
                    .w
                    .saturating_add(strip);
                let start = width_presets.partition_point(|ratio| {
                    ColumnWidth::Proportion(*ratio).resolve(area.size.w, layout.column_gap)
                        <= current
                });
                let next = width_presets[start..]
                    .iter()
                    .chain(&width_presets[..start])
                    .find(|ratio| {
                        let width = ColumnWidth::Proportion(**ratio)
                            .resolve(area.size.w, layout.column_gap)
                            .saturating_sub(strip);
                        windows.iter().all(|window| {
                            window.size_constraints().constrain((width, 1).into()).w == width
                        })
                    })
                    .ok_or(LayoutError::ConstraintConflict)?;
                self.columns[column].full_width = false;
                self.columns[column].width = Some(ColumnWidth::Proportion(*next));
            }
            LayoutOperation::ToggleFullWidth => {
                self.normal_column(server, column)?;
                let area = layout
                    .area(self.view(server).work_area().unwrap())
                    .ok_or(LayoutError::ConstraintConflict)?;
                let windows: Vec<_> = self
                    .visible(server, column)
                    .map(|mapping| server.window(mapping.id()).unwrap())
                    .collect();
                let strip = if self.is_tabbed(&self.columns[column], &windows) {
                    WindowTabGroup::WIDTH
                } else {
                    0
                };
                let current = self.sizes(&self.columns[column], &windows, layout, area.size)?[0]
                    .w
                    .saturating_add(strip);
                if self.columns[column].full_width || current == area.size.w {
                    let saved = self.columns[column]
                        .width
                        .unwrap_or(ColumnWidth::Proportion(layout.column_width));
                    if saved.resolve(area.size.w, layout.column_gap) >= area.size.w {
                        self.columns[column].width = Some(ColumnWidth::Proportion(0.5));
                    }
                    self.columns[column].full_width = false;
                } else {
                    let width = area.size.w.saturating_sub(strip);
                    if width < 1
                        || self.visible(server, column).any(|mapping| {
                            let window = server.window(mapping.id()).unwrap();
                            let height = window.tiled_geometry().unwrap().size.h;
                            window
                                .size_constraints()
                                .constrain((width, height).into())
                                .w
                                != width
                        })
                    {
                        return Err(LayoutError::ConstraintConflict);
                    }
                    self.columns[column].full_width = true;
                }
            }
            LayoutOperation::Move(Direction::Left | Direction::Right) => {
                let (direction, delta) = match operation {
                    LayoutOperation::Move(Direction::Left) => {
                        (HorizontalDirection::Left, swap_direction(Direction::Left))
                    }
                    _ => (
                        HorizontalDirection::Right,
                        swap_direction(Direction::Right),
                    ),
                };
                let Some(other) = self.adjacent(server, column, direction) else {
                    return Ok(OperationOutcome::Unchanged);
                };
                let moved: Vec<_> = self
                    .visible(server, column)
                    .map(|mapping| mapping.id().clone())
                    .collect();
                let displaced: Vec<_> = self
                    .visible(server, other)
                    .map(|mapping| mapping.id().clone())
                    .collect();
                self.columns.swap(column, other);
                swap_animation = Some((moved, displaced, delta));
            }
            LayoutOperation::Move(direction) => {
                let Some(other) = self.focus_target(server, source, direction) else {
                    return Ok(OperationOutcome::Unchanged);
                };
                let (_, other_row) = self.position(&other).unwrap();
                self.columns[column].members.swap(row, other_row);
                swap_animation = Some((vec![source.clone()], vec![other], swap_direction(direction)));
            }
            LayoutOperation::Join(direction) => {
                self.normal_column(server, column)?;
                let Some(other) = self.adjacent(server, column, direction) else {
                    return Ok(OperationOutcome::Unchanged);
                };
                self.normal_column(server, other)?;
                if !self.accepts_tab_member(server, other, source) {
                    return Err(OperationError::Unsupported.into());
                }
                let mapping = self.columns[column].members.remove(row);
                if let Some(collection) = &mut self.columns[column].collection {
                    collection.forget(&mapping);
                }
                self.heights.remove(&mapping);
                self.columns[other].members.push(mapping);
            }
            LayoutOperation::Split(direction) => {
                self.normal_column(server, column)?;
                if self.columns[column].members.len() == 1 {
                    return Ok(OperationOutcome::Unchanged);
                }
                let mapping = self.columns[column].members.remove(row);
                if let Some(collection) = &mut self.columns[column].collection {
                    collection.forget(&mapping);
                }
                let next = self.new_column(vec![mapping], self.columns[column].width);
                self.columns.insert(
                    column + usize::from(matches!(direction, HorizontalDirection::Right)),
                    next,
                );
            }
        }
        self.prune_columns();
        match self.apply(server, layout, None, None, strict) {
            Ok(applied) => {
                if let Some((moved, displaced, delta)) = swap_animation {
                    server.animate_window_swap(&moved, &displaced, delta);
                }
                Ok(if applied.outcome == OperationOutcome::Unchanged {
                    OperationOutcome::Applied
                } else {
                    applied.outcome
                })
            }
            Err(error) => {
                self.columns = previous;
                self.heights = heights;
                self.centered = centered;
                Err(error)
            }
        }
    }

    pub(super) fn normal_column(
        &self,
        server: &WaylandServer,
        column: usize,
    ) -> Result<(), LayoutError> {
        for mapping in self.visible(server, column) {
            let window = server.window(mapping.id()).unwrap();
            if window.is_changing_mode() {
                return Err(OperationError::Busy.into());
            }
            if window.mode() != WindowMode::Normal {
                return Err(OperationError::Unsupported.into());
            }
        }
        Ok(())
    }

    pub(super) fn admit(
        &self,
        server: &WaylandServer,
        source: &WindowId,
    ) -> Result<(), LayoutError> {
        if server.session_locked() {
            return Err(OperationError::Locked.into());
        }
        if !server.input_active() {
            return Err(OperationError::Inactive.into());
        }
        if self.view(server).work_area().is_none() {
            return Err(OperationError::NoOutput.into());
        }
        if server.window_interacting() || server.pointer_grabbed() || server.touch_grabbed() {
            return Err(OperationError::Busy.into());
        }
        let window = server
            .window(source)
            .filter(|window| window.is_mapped())
            .ok_or(OperationError::StaleTarget)?;
        if window.is_changing_mode() {
            return Err(OperationError::Busy.into());
        }
        if window.tiled_geometry().is_none() || window.parent().is_some() {
            return Err(OperationError::Unsupported.into());
        }
        if window.is_minimized() || server.keyboard_focus_target(source).as_ref() != Some(source) {
            return Err(OperationError::BlockedTarget.into());
        }
        Ok(())
    }

    pub(in super::super) fn swap(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        source: &WindowId,
        target: &WindowId,
    ) -> bool {
        if self.admit(server, source).is_err() || self.admit(server, target).is_err() {
            return false;
        }
        self.refresh(server);
        let (a, ar) = self.position(source).unwrap();
        let (b, br) = self.position(target).unwrap();
        let previous = self.columns.clone();
        let mapping = self.columns[a].members[ar].clone();
        self.columns[a].members[ar] = self.columns[b].members[br].clone();
        self.columns[b].members[br] = mapping;
        match self.apply(server, layout, None, None, true) {
            Ok(_) => true,
            Err(LayoutError::Operation(_) | LayoutError::ConstraintConflict) => {
                self.columns = previous;
                false
            }
            Err(error) => panic!("Invalid scrolling swap: {error}"),
        }
    }
}
