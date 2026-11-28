use super::*;

impl Scrolling {
    pub(super) fn tab_group_app(&self, windows: &[&Window]) -> Option<String> {
        let (first, rest) = windows.split_first()?;
        let app = first.app_id().filter(|app| !app.is_empty())?;
        (!rest.is_empty()
            && windows.iter().all(|window| {
                window.accepts_tab_collection() && window.mode() == WindowMode::Normal
            })
            && rest
                .iter()
                .all(|window| window.app_id().as_deref() == Some(&app)))
        .then_some(app)
    }

    fn window_rule_tabbed(&self, window: &Window) -> bool {
        let app_id = window.app_id();
        let title = window.title();
        self.tabbed_rules
            .iter()
            .rev()
            .find(|(matcher, _)| matcher.matches(app_id.as_deref(), title.as_deref()))
            .is_some_and(|(_, enabled)| *enabled)
    }

    pub(super) fn is_tabbed(&self, column: &Column, windows: &[&Window]) -> bool {
        match column.tabbed {
            Some(false) => false,
            Some(true) => {
                windows.len() >= 2
                    && windows.iter().all(|window| {
                        window.accepts_tab_collection() && window.mode() == WindowMode::Normal
                    })
            }
            None if self.tabbed_rules.is_empty() => false,
            None => {
                windows.len() >= 2
                    && windows.iter().all(|window| {
                        window.accepts_tab_collection()
                            && window.mode() == WindowMode::Normal
                            && self.window_rule_tabbed(window)
                    })
            }
        }
    }

    pub(super) fn sizes(
        &self,
        column: &Column,
        windows: &[&Window],
        layout: Layout,
        area: Size<i32, Logical>,
    ) -> Result<Vec<Size<i32, Logical>>, LayoutError> {
        let minimum: Vec<_> = windows
            .iter()
            .map(|window| window.size_constraints().constrain((1, 1).into()))
            .collect();
        let maximum: Vec<_> = windows
            .iter()
            .map(|window| {
                window
                    .size_constraints()
                    .constrain((i32::MAX, i32::MAX).into())
            })
            .collect();
        let lower = minimum.iter().map(|size| size.w).max().unwrap();
        let upper = maximum.iter().map(|size| size.w).min().unwrap();
        let base = ColumnWidth::Proportion(layout.column_width).resolve(area.w, layout.column_gap);
        let desired = if column.full_width {
            area.w
        } else if self
            .configured_width
            .is_none_or(|configured| configured == layout.column_width)
        {
            column
                .width
                .map_or(base, |width| width.resolve(area.w, layout.column_gap))
        } else {
            base
        };
        if self.is_tabbed(column, windows) {
            let width = desired.saturating_sub(WindowTabGroup::WIDTH).max(1);
            let height = column.height.unwrap_or(area.h).min(area.h);
            return Ok(windows
                .iter()
                .map(|window| window.size_constraints().constrain((width, height).into()))
                .collect());
        }
        if lower > upper {
            return Err(LayoutError::ConstraintConflict);
        }
        let width = desired.clamp(lower, upper);
        if windows.len() == 1 {
            let mapping = windows[0].mapping().unwrap();
            let height = self
                .returns
                .get(&mapping)
                .map(|slot| slot.size.h)
                .or(column.height)
                .unwrap_or(area.h)
                .min(area.h);
            return Ok(vec![
                windows[0]
                    .size_constraints()
                    .constrain((width, height).into()),
            ]);
        }
        let count = windows.len();
        let available = i64::from(area.h) - (count as i64 - 1) * i64::from(layout.column_gap);
        if minimum.iter().map(|size| i64::from(size.h)).sum::<i64>() > available {
            return Err(LayoutError::ConstraintConflict);
        }
        let automatic: Vec<_> = windows
            .iter()
            .map(|window| !self.heights.contains_key(&window.mapping().unwrap()))
            .collect();
        let mut heights: Vec<_> = windows
            .iter()
            .enumerate()
            .map(|(index, window)| {
                i64::from(
                    self.heights
                        .get(&window.mapping().unwrap())
                        .copied()
                        .unwrap_or((available / count as i64) as i32),
                )
                .clamp(i64::from(minimum[index].h), i64::from(maximum[index].h))
            })
            .collect();
        let mut difference = available - heights.iter().sum::<i64>();
        for automatic_only in [true, false] {
            while difference != 0 {
                let free: Vec<_> = (0..count)
                    .filter(|index| {
                        (!automatic_only || automatic[*index])
                            && if difference > 0 {
                                heights[*index] < i64::from(maximum[*index].h)
                            } else {
                                heights[*index] > i64::from(minimum[*index].h)
                            }
                    })
                    .collect();
                if free.is_empty() {
                    break;
                }
                let step = (difference.abs() / free.len() as i64).max(1);
                for index in free {
                    if difference == 0 {
                        break;
                    }
                    let capacity = if difference > 0 {
                        i64::from(maximum[index].h) - heights[index]
                    } else {
                        heights[index] - i64::from(minimum[index].h)
                    };
                    let delta = difference.signum() * step.min(difference.abs()).min(capacity);
                    heights[index] += delta;
                    difference -= delta;
                }
            }
        }
        if difference < 0 {
            return Err(LayoutError::ConstraintConflict);
        }
        let sizes: Vec<_> = heights
            .into_iter()
            .map(|height| (width, height as i32).into())
            .collect();
        if windows
            .iter()
            .zip(&sizes)
            .any(|(window, size)| window.size_constraints().constrain(*size) != *size)
        {
            return Err(LayoutError::ConstraintConflict);
        }
        Ok(sizes)
    }

    pub(super) fn normalize(&mut self, server: &WaylandServer, layout: Layout) {
        let Some(area) = self
            .view(server)
            .work_area()
            .and_then(|area| layout.area(area))
        else {
            return;
        };
        loop {
            let invalid = self.columns.iter().enumerate().find_map(|(index, column)| {
                let windows: Vec<_> = self
                    .visible(server, index)
                    .map(|mapping| server.window(mapping.id()).unwrap())
                    .collect();
                (windows.len() > 1 && self.sizes(column, &windows, layout, area.size).is_err())
                    .then(|| (index, windows.last().unwrap().mapping().unwrap()))
            });
            let Some((column, mapping)) = invalid else {
                break;
            };
            let row = self.columns[column]
                .members
                .iter()
                .position(|member| *member == mapping)
                .unwrap();
            self.columns[column].members.remove(row);
            let next = self.new_column(vec![mapping.clone()], self.columns[column].width);
            self.columns.insert(column + 1, next);
            self.heights.remove(&mapping);
            log::warn!(target: "afar::layout", "Window {:?} moved to its own column because committed constraints or the output no longer fit the shared column", mapping.id());
        }
    }

    pub(super) fn resize_height(
        &mut self,
        server: &WaylandServer,
        layout: Layout,
        column: usize,
        target: &WindowMapping,
        desired: i32,
        above: bool,
    ) -> Result<(), LayoutError> {
        let windows: Vec<_> = self
            .visible(server, column)
            .map(|mapping| server.window(mapping.id()).unwrap())
            .collect();
        if windows.len() == 1 || self.is_tabbed(&self.columns[column], &windows) {
            if windows.len() == 1 {
                self.heights.remove(target);
            }
            self.columns[column].height = None;
            if self
                .view(server)
                .work_area()
                .and_then(|area| layout.area(area))
                .is_some_and(|area| desired < area.size.h)
            {
                self.columns[column].height = Some(desired);
            }
            return Ok(());
        }
        let index = windows
            .iter()
            .position(|window| window.id() == target.id())
            .unwrap();
        let other = if above && index > 0 {
            index - 1
        } else if index + 1 < windows.len() {
            index + 1
        } else {
            index - 1
        };
        let current = windows[index].tiled_geometry().unwrap().size;
        let neighbor = windows[other].tiled_geometry().unwrap().size;
        let min = windows[index]
            .size_constraints()
            .constrain((current.w, 1).into())
            .h;
        let max = windows[index]
            .size_constraints()
            .constrain((current.w, i32::MAX).into())
            .h;
        let other_min = windows[other]
            .size_constraints()
            .constrain((neighbor.w, 1).into())
            .h;
        let other_max = windows[other]
            .size_constraints()
            .constrain((neighbor.w, i32::MAX).into())
            .h;
        let lower = (i64::from(min) - i64::from(current.h))
            .max(i64::from(neighbor.h) - i64::from(other_max));
        let upper = (i64::from(max) - i64::from(current.h))
            .min(i64::from(neighbor.h) - i64::from(other_min));
        if lower > upper {
            return Err(LayoutError::ConstraintConflict);
        }
        let delta = (i64::from(desired) - i64::from(current.h)).clamp(lower, upper);
        for (row, window) in windows.iter().enumerate() {
            let height = i64::from(window.tiled_geometry().unwrap().size.h)
                + if row == index {
                    delta
                } else if row == other {
                    -delta
                } else {
                    0
                };
            self.heights
                .insert(window.mapping().unwrap(), height as i32);
        }
        Ok(())
    }
}
