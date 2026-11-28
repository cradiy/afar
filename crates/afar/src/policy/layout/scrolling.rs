use std::collections::HashMap;

use afar_core::wayland::{SpaceId, WindowLayoutResize, WindowMapping, WindowTabGroup};
use smithay::output::WeakOutput;
use smithay::utils::{Logical, Rectangle, Serial, Size};

use super::*;

mod columns;
mod drop;
mod outputs;
mod pan;
mod sizing;
mod tab_group;
pub(super) use outputs::Scrollings;

#[derive(Clone)]
struct Column {
    id: u64,
    members: Vec<WindowMapping>,
    width: Option<ColumnWidth>,
    full_width: bool,
    height: Option<i32>,
    focused: Option<WindowMapping>,
    tabbed: Option<bool>,
    collection: Option<tab_group::TabCollection>,
}

#[derive(Clone, Copy)]
enum ColumnWidth {
    Fixed(i32),
    Proportion(f64),
}

impl ColumnWidth {
    fn resolve(self, area: i32, gap: i32) -> i32 {
        match self {
            Self::Fixed(width) => width,
            Self::Proportion(1.) => area,
            Self::Proportion(ratio) => (f64::from(area.saturating_sub(gap).max(1)) * ratio)
                .round()
                .max(1.) as i32,
        }
    }
}

#[derive(Clone)]
struct ReturnSlot {
    column: u64,
    row: usize,
    before: Option<WindowMapping>,
    after: Option<WindowMapping>,
    size: Size<i32, Logical>,
}

#[derive(Clone, Copy)]
struct Centered {
    column: u64,
    focus_column: Option<u64>,
}

pub(super) struct Scrolling {
    space: SpaceId,
    output: WeakOutput,
    offset: i64,
    centered: Option<Centered>,
    drop_preview: Option<drop::Preview>,
    pan: Option<pan::Pan>,
    focused: Option<WindowMapping>,
    configured_width: Option<f64>,
    columns: Vec<Column>,
    returns: HashMap<WindowMapping, ReturnSlot>,
    next_column: u64,
    heights: HashMap<WindowMapping, i32>,
    resizing: Option<Resize>,
    tabbed_rules: std::rc::Rc<[(crate::config::WindowMatch, bool)]>,
    pending_tab_identity: std::collections::HashSet<WindowMapping>,
}

struct Resize {
    serial: Serial,
    columns: Vec<Column>,
    heights: HashMap<WindowMapping, i32>,
    delta: Option<smithay::utils::Point<f64, Logical>>,
}

struct Projection {
    placements: Vec<WindowPlacement>,
    tabs: Vec<WindowTabGroup>,
    offset: i64,
    centered: Option<Centered>,
    waiting: bool,
}

pub(super) struct Applied {
    pub(super) outcome: OperationOutcome,
    pub(super) waiting: bool,
}

impl Scrolling {
    fn new(space: SpaceId, output: WeakOutput) -> Self {
        Self {
            space,
            output,
            offset: 0,
            centered: None,
            drop_preview: None,
            pan: None,
            focused: None,
            configured_width: None,
            columns: Vec::new(),
            returns: HashMap::new(),
            next_column: 0,
            heights: HashMap::new(),
            resizing: None,
            tabbed_rules: std::rc::Rc::from([]),
            pending_tab_identity: Default::default(),
        }
    }

    fn view<'a>(&self, server: &'a WaylandServer) -> LayoutView<'a> {
        server
            .layout_view()
            .for_space(self.space)
            .and_then(|view| view.for_output(&self.output))
            .expect("scrolling state belongs to a live space and output")
    }

    fn owns(&self, window: &Window) -> bool {
        window.space() == self.space && window.output_identity().as_ref() == Some(&self.output)
    }

    fn focused_mapping(&self, server: &WaylandServer) -> Option<WindowMapping> {
        server
            .keyboard_focus()
            .and_then(|id| server.window(id))
            .filter(|window| self.owns(window))
            .and_then(Window::mapping)
            .or_else(|| {
                self.focused
                    .as_ref()
                    .filter(|mapping| {
                        server.window(mapping.id()).is_some_and(|window| {
                            self.owns(window)
                                && !window.is_minimized()
                                && window.mapping().as_ref() == Some(*mapping)
                        })
                    })
                    .cloned()
            })
    }

    pub(super) fn clear_center(&mut self) {
        self.centered = None;
    }

    fn focused_column(&self, server: &WaylandServer) -> Option<u64> {
        let focused = self.focused_mapping(server)?;
        let mut root = server.window(focused.id())?;
        while let Some(parent) = root.parent() {
            root = server.window(parent).unwrap();
        }
        let (column, _) = self.position(root.id())?;
        self.visible(server, column)
            .any(|mapping| mapping.id() == root.id())
            .then_some(self.columns[column].id)
    }

    pub(super) fn focus_changed(&self, server: &WaylandServer) -> bool {
        self.focused != self.focused_mapping(server)
    }

    pub(super) fn apply(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        request: Option<(&WindowId, Option<Rectangle<i32, Logical>>)>,
        resize: Option<&WindowLayoutResize>,
        strict: bool,
    ) -> Result<Applied, LayoutError> {
        if server.session_locked() {
            return Err(OperationError::Locked.into());
        }
        if resize.is_none()
            && (server.window_interacting() || server.pointer_grabbed() || server.touch_grabbed())
        {
            return Err(OperationError::Busy.into());
        }
        let mut projection = self.prepare(server, layout, request, strict)?;
        if projection.waiting && (strict || request.is_some()) {
            return Err(OperationError::Busy.into());
        }
        let placements = std::mem::take(&mut projection.placements);
        let outcome = if let Some(resize) = resize {
            server.arrange_layout_resize(resize, |_| placements)
        } else {
            server.arrange_output_windows(&self.output, |_| placements)
        }?;
        let waiting = projection.waiting;
        self.committed(server, layout, projection, outcome);
        Ok(Applied { outcome, waiting })
    }

    fn prepare(
        &mut self,
        server: &WaylandServer,
        layout: Layout,
        request: Option<(&WindowId, Option<Rectangle<i32, Logical>>)>,
        strict: bool,
    ) -> Result<Projection, LayoutError> {
        self.refresh(server);
        if !strict {
            self.normalize(server, layout);
        }
        let focused = self.focused_mapping(server);
        let view = self.view(server);
        let mut projection = self.project(
            &view,
            layout,
            focused.as_ref().map(WindowMapping::id),
            request,
        )?;
        projection.waiting |= defer_mode_transitions(&view, &mut projection.placements);
        Ok(projection)
    }

    fn committed(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        projection: Projection,
        outcome: OperationOutcome,
    ) {
        if outcome != OperationOutcome::Unchanged
            && self
                .view(server)
                .work_area()
                .is_some_and(|area| layout.area(area).is_none())
        {
            log::warn!("No scrolling area remains after padding; windows retained as floating");
        }
        server.set_window_tabs(&self.output, projection.tabs);
        let focused = self.focused_mapping(server);
        if focused != self.focused {
            log::info!(target: "afar::layout", "Scrolling focus={focused:?} viewport_offset={}", projection.offset);
        }
        self.offset = projection.offset;
        self.centered = projection.centered;
        if let Some(focused) = &focused
            && let Some((column, _)) = self.position(focused.id())
        {
            self.columns[column].focused = Some(focused.clone());
        }
        self.focused = focused;
        if self
            .configured_width
            .is_some_and(|previous| previous != layout.column_width)
        {
            for column in &mut self.columns {
                column.width = None;
            }
        }
        self.configured_width = Some(layout.column_width);
    }

    fn project(
        &self,
        view: &LayoutView<'_>,
        layout: Layout,
        focus: Option<&WindowId>,
        request: Option<(&WindowId, Option<Rectangle<i32, Logical>>)>,
    ) -> Result<Projection, LayoutError> {
        let mut placements = Vec::new();
        let mut tabs = Vec::new();
        for window in view
            .windows()
            .filter(|window| window.parent().is_some() && window.tiled_geometry().is_some())
        {
            placements.push(WindowPlacement::RestoreFloating {
                target: window.mapping().unwrap(),
            });
        }
        if let Some((target, Some(geometry))) = request {
            placements.push(WindowPlacement::FloatingOverride {
                target: view.window(target).unwrap().mapping().unwrap(),
                geometry: Some(geometry),
            });
        }
        let Some(work_area) = view.work_area() else {
            if request.is_some_and(|(_, geometry)| geometry.is_none()) {
                return Err(OperationError::NoOutput.into());
            }
            return Ok(Projection {
                placements,
                tabs,
                offset: self.offset,
                centered: None,
                waiting: false,
            });
        };
        let Some(area) = layout.area(work_area) else {
            if request.is_some_and(|(_, geometry)| geometry.is_none()) {
                return Err(LayoutError::ConstraintConflict);
            }
            placements.extend(without_layout_area(view, request.map(|(target, _)| target)));
            return Ok(Projection {
                placements,
                tabs,
                offset: 0,
                centered: None,
                waiting: false,
            });
        };
        let mut columns = Vec::new();
        let output = view.output_area().unwrap();
        let mut x = 0i64;
        for column in &self.columns {
            let windows: Vec<_> = column
                .members
                .iter()
                .filter_map(|mapping| {
                    view.window(mapping.id()).filter(|window| {
                        window.location().is_some()
                            && !window.is_minimized()
                            && !request
                                .filter(|(target, _)| *target == window.id())
                                .map_or(window.has_floating_override(), |(_, geometry)| {
                                    geometry.is_some()
                                })
                    })
                })
                .collect();
            if windows.is_empty() {
                continue;
            }
            let tabbed = self.is_tabbed(column, &windows);
            let sizes = self.sizes(column, &windows, layout, area.size)?;
            let extent = match windows[0].mode() {
                WindowMode::Normal => sizes
                    .iter()
                    .map(|size| size.w)
                    .max()
                    .unwrap()
                    .saturating_add(if tabbed { WindowTabGroup::WIDTH } else { 0 }),
                WindowMode::Maximized => work_area.size.w,
                WindowMode::Fullscreen => output.size.w,
            };
            let mut top = 0;
            let rows: Vec<_> = windows
                .into_iter()
                .zip(sizes)
                .map(|(window, size)| {
                    let row = (window, top, size);
                    if !tabbed {
                        top += i64::from(size.h) + i64::from(layout.column_gap);
                    }
                    row
                })
                .collect();
            columns.push((column, rows, x, extent, tabbed));
            x += i64::from(extent) + i64::from(layout.column_gap);
        }
        let total = (x - i64::from(layout.column_gap)).max(0);
        let mut offset = self
            .offset
            .clamp(0, (total - i64::from(area.size.w)).max(0));
        let mut root = focus.and_then(|id| view.window(id));
        while let Some(window) = root
            && let Some(parent) = window.parent()
        {
            root = view.window(parent);
        }
        let focused = columns.iter().find(|(_, rows, _, _, _)| {
            rows.iter()
                .any(|(window, _, _)| root.is_some_and(|root| root.id() == window.id()))
        });
        let centered = self.centered.filter(|centered| {
            centered.focus_column == focused.map(|(column, _, _, _, _)| column.id)
        });
        let center = centered.and_then(|centered| {
            columns.iter().find(|(column, rows, _, _, _)| {
                column.id == centered.column
                    && rows.iter().all(|(window, _, _)| {
                        window.mode() == WindowMode::Normal && !window.is_changing_mode()
                    })
            })
        });
        let centered = if let Some((_, _, left, extent, _)) = center {
            offset = *left - (i64::from(area.size.w) - i64::from(*extent)).max(0) / 2;
            centered
        } else {
            if let Some((_, rows, left, extent, _)) = focused {
                let right = *left + i64::from(*extent);
                if rows[0].0.mode() != WindowMode::Normal {
                    let target = if rows[0].0.mode() == WindowMode::Fullscreen {
                        output
                    } else {
                        work_area
                    };
                    offset = *left + i64::from(area.loc.x) - i64::from(target.loc.x);
                } else if *left < offset || *extent > area.size.w {
                    offset = *left;
                } else if right > offset + i64::from(area.size.w) {
                    offset = right - i64::from(area.size.w);
                }
            }
            None
        };
        let mut branches: HashMap<&WindowId, Vec<&Window>> = HashMap::new();
        for child in view.windows().filter(|child| {
            child.parent().is_some()
                && child.tiled_geometry().is_none()
                && child.mode() == WindowMode::Normal
                && !child.is_changing_mode()
                && !child.is_minimized()
        }) {
            let mut parent = child.parent().and_then(|id| view.window(id));
            while let Some(ancestor) = parent
                && ancestor.parent().is_some()
            {
                parent = ancestor.parent().and_then(|id| view.window(id));
            }
            if let Some(parent) = parent {
                branches.entry(parent.id()).or_default().push(child);
            }
        }
        let mut waiting = false;
        for (column, rows, left, extent, tabbed) in &columns {
            if *tabbed {
                let members: Vec<_> = rows
                    .iter()
                    .map(|(window, _, _)| window.mapping().unwrap())
                    .collect();
                let selected = root
                    .and_then(|window| members.iter().position(|id| id.id() == window.id()))
                    .or_else(|| {
                        column
                            .focused
                            .as_ref()
                            .and_then(|id| members.iter().position(|member| member == id))
                    })
                    .or_else(|| {
                        column.focused.as_ref().and_then(|id| {
                            let index = column.members.iter().position(|member| member == id)?;
                            column.members[index..]
                                .iter()
                                .chain(column.members[..index].iter().rev())
                                .find_map(|member| members.iter().position(|id| id == member))
                        })
                    })
                    .unwrap_or(0);
                tabs.push(WindowTabGroup { members, selected });
            }
            for (window, top, size) in rows {
                // Content coordinates remain wide; only far-offscreen scene positions saturate.
                let tab_width = if *tabbed {
                    i64::from(WindowTabGroup::WIDTH)
                } else {
                    0
                };
                let x = (i64::from(area.loc.x) + left - offset + tab_width).clamp(
                    i64::from(i32::MIN),
                    i64::from(i32::MAX) - i64::from(size.w.max(*extent)),
                ) as i32;
                let y = (i64::from(area.loc.y) + top)
                    .clamp(i64::from(i32::MIN), i64::from(i32::MAX) - i64::from(size.h))
                    as i32;
                let geometry = Rectangle::new((x, y).into(), *size);
                let joining = request
                    .is_some_and(|(target, geometry)| target == window.id() && geometry.is_none());
                let mode_origin = (
                    x,
                    if window.mode() == WindowMode::Fullscreen {
                        output.loc.y
                    } else if window.mode() == WindowMode::Maximized {
                        work_area.loc.y
                    } else {
                        area.loc.y
                    },
                )
                    .into();
                let changed = window.tiled_geometry() != Some(geometry)
                    || window.location_for_placement(geometry.loc) != window.location()
                    || window.scrolling_origin() != Some(mode_origin)
                    || window.is_constraint_floating()
                    || joining;
                if changed {
                    if window.is_changing_mode() && window.tiled_geometry().is_some() {
                        waiting = true;
                    } else if window.tiled_geometry().is_some()
                        || (window.mode() == WindowMode::Normal && !window.is_changing_mode())
                    {
                        placements.push(if joining {
                            WindowPlacement::JoinTiled {
                                target: window.mapping().unwrap(),
                                geometry,
                            }
                        } else {
                            WindowPlacement::Scrolling {
                                target: window.mapping().unwrap(),
                                geometry,
                                mode_origin,
                            }
                        });
                    }
                }
                if let Some(old) = window.tiled_geometry()
                    && !window.is_changing_mode()
                {
                    let dx = i64::from(geometry.loc.x) - i64::from(old.loc.x);
                    let dy = i64::from(geometry.loc.y) - i64::from(old.loc.y);
                    if dx != 0 || dy != 0 {
                        for child in branches.get(window.id()).into_iter().flatten() {
                            if let Some(location) = child.location() {
                                placements.push(WindowPlacement::Floating {
                                    target: child.mapping().unwrap(),
                                    location: (
                                        (i64::from(location.x) + dx)
                                            .clamp(i64::from(i32::MIN), i64::from(i32::MAX))
                                            as i32,
                                        (i64::from(location.y) + dy)
                                            .clamp(i64::from(i32::MIN), i64::from(i32::MAX))
                                            as i32,
                                    )
                                        .into(),
                                    size: None,
                                });
                            }
                        }
                    }
                }
            }
        }
        if let Some((target, None)) = request
            && !placements.iter().any(|placement| matches!(placement, WindowPlacement::JoinTiled { target: mapping, .. } if mapping.id() == target))
        {
            placements.push(WindowPlacement::FloatingOverride { target: view.window(target).unwrap().mapping().unwrap(), geometry: None });
        }
        Ok(Projection {
            placements,
            tabs,
            offset,
            centered,
            waiting,
        })
    }

    pub(super) fn resize_by(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        target: &WindowId,
        delta: smithay::utils::Point<i32, Logical>,
    ) -> Result<OperationOutcome, OperationError> {
        self.refresh(server);
        if server.session_locked() {
            return Err(OperationError::Locked);
        }
        let window = server
            .window(target)
            .filter(|window| window.is_mapped())
            .ok_or(OperationError::StaleTarget)?;
        if window.is_minimized() {
            return Err(OperationError::BlockedTarget);
        }
        if window.mode() != WindowMode::Normal {
            return Err(OperationError::Unsupported);
        }
        if delta == (0, 0).into() {
            return Ok(OperationOutcome::Unchanged);
        }
        if window.is_changing_mode() {
            return Err(OperationError::Busy);
        }
        let mapping = window.mapping().unwrap();
        let current = window.tiled_geometry().unwrap().size;
        let size = window.size_constraints().constrain(
            (
                current.w.saturating_add(delta.x).max(1),
                current.h.saturating_add(delta.y).max(1),
            )
                .into(),
        );
        self.resize_to(server, layout, &mapping, size, None, false)
            .map_err(|error| match error {
                LayoutError::Operation(error) => error,
                LayoutError::ConstraintConflict => OperationError::Unsupported,
                error => panic!("Invalid scrolling resize: {error}"),
            })
    }

    fn resize_to(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        target: &WindowMapping,
        size: Size<i32, Logical>,
        resize: Option<&WindowLayoutResize>,
        above: bool,
    ) -> Result<OperationOutcome, LayoutError> {
        let (column, _) = self.position(target.id()).unwrap();
        let old_full_width = self.columns[column].full_width;
        let current_width = server
            .window(target.id())
            .unwrap()
            .tiled_geometry()
            .unwrap()
            .size
            .w;
        if size.w != current_width {
            self.columns[column].full_width = false;
        }
        let old_width = self.columns[column].width;
        if size.w != current_width {
            let windows: Vec<_> = self
                .visible(server, column)
                .map(|mapping| server.window(mapping.id()).unwrap())
                .collect();
            let strip = if self.is_tabbed(&self.columns[column], &windows) {
                WindowTabGroup::WIDTH
            } else {
                0
            };
            self.columns[column].width = Some(ColumnWidth::Fixed(size.w.saturating_add(strip)));
        }
        let old_height = self.columns[column].height;
        let old_heights = self.heights.clone();
        if let Err(error) = self.resize_height(server, layout, column, target, size.h, above) {
            self.columns[column].full_width = old_full_width;
            self.columns[column].width = old_width;
            self.columns[column].height = old_height;
            self.heights = old_heights;
            return Err(error);
        }
        let result = self.apply(server, layout, None, resize, true);
        if result.is_err() {
            self.columns[column].full_width = old_full_width;
            self.columns[column].width = old_width;
            self.columns[column].height = old_height;
            self.heights = old_heights;
        }
        result.map(|applied| applied.outcome)
    }

    pub(super) fn update_resize(
        &mut self,
        server: &mut WaylandServer,
        layout: Layout,
        event: WindowLayoutResize,
    ) -> bool {
        self.refresh(server);
        if self
            .resizing
            .as_ref()
            .is_none_or(|session| session.serial != event.serial)
        {
            self.resizing = Some(Resize {
                serial: event.serial,
                columns: self.columns.clone(),
                heights: self.heights.clone(),
                delta: None,
            });
        }
        if event.cancelled {
            let original = self.resizing.take().unwrap();
            self.columns = original.columns;
            self.heights = original.heights;
            return true;
        }
        let session = self.resizing.as_mut().unwrap();
        if !event.finished && session.delta == Some(event.delta) {
            return false;
        }
        session.delta = Some(event.delta);
        let Some(window) = server
            .window(event.target.id())
            .filter(|window| window.mapping().as_ref() == Some(&event.target))
        else {
            self.resizing = None;
            return false;
        };
        let edge = event.edges as u32;
        let size = window.size_constraints().constrain(
            (
                (f64::from(event.initial.size.w)
                    + if edge & 4 != 0 {
                        -event.delta.x
                    } else if edge & 8 != 0 {
                        event.delta.x
                    } else {
                        0.
                    })
                .round()
                .clamp(1., f64::from(i32::MAX)) as i32,
                (f64::from(event.initial.size.h)
                    + if edge & 1 != 0 {
                        -event.delta.y
                    } else if edge & 2 != 0 {
                        event.delta.y
                    } else {
                        0.
                    })
                .round()
                .clamp(1., f64::from(i32::MAX)) as i32,
            )
                .into(),
        );
        let result = self.resize_to(
            server,
            layout,
            &event.target,
            size,
            (!event.finished).then_some(&event),
            edge & 1 != 0,
        );
        if event.finished {
            self.resizing = None;
        }
        match result {
            Ok(outcome) => event.finished || outcome != OperationOutcome::Unchanged,
            Err(LayoutError::Operation(
                OperationError::Busy
                | OperationError::Locked
                | OperationError::StaleTarget
                | OperationError::Unsupported,
            )) => event.finished,
            Err(LayoutError::ConstraintConflict) => event.finished,
            Err(error) => panic!("Invalid scrolling input proposal: {error}"),
        }
    }
}
