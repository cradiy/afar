use afar_core::wayland::{
    OperationError, OperationOutcome, SnapCell, SnapPickerView, WaylandServer, Window, WindowId,
    WindowMapping, WindowMode, WindowMove,
};
use smithay::{
    output::WeakOutput,
    utils::{Logical, Point, Rectangle},
};

use crate::commands::{Direction, Shortcuts, SnapKey as Key};

#[derive(Default)]
pub(super) struct Snap {
    picker: Option<Picker>,
}

struct Picker {
    mapping: WindowMapping,
    area: Rectangle<i32, Logical>,
    view: SnapPickerView,
}

const TEMPLATES: &[&[(i32, i32, i32, i32)]] = &[
    &[(0, 0, 3, 2), (3, 0, 6, 2)],
    &[(0, 0, 4, 2), (4, 0, 6, 2)],
    &[(0, 0, 3, 1), (3, 0, 6, 1), (0, 1, 3, 2), (3, 1, 6, 2)],
];

fn cell(
    area: Rectangle<i32, Logical>,
    (x1, y1, x2, y2): (i32, i32, i32, i32),
) -> Rectangle<i32, Logical> {
    let x = |part| (i64::from(area.size.w) * i64::from(part) / 6) as i32;
    let y = |part| (i64::from(area.size.h) * i64::from(part) / 2) as i32;
    Rectangle::new(
        area.loc + Point::from((x(x1), y(y1))),
        (x(x2) - x(x1), y(y2) - y(y1)).into(),
    )
}

impl Picker {
    fn window<'a>(&self, server: &'a WaylandServer) -> Option<&'a Window> {
        server.window(self.mapping.id()).filter(|window| {
            eligible(window)
                && window.matches_mapping(&self.mapping)
                && window.output_identity().as_ref() == Some(&self.view.output)
                && super::window_work_area(&server.layout_view(), window) == Some(self.area)
        })
    }

    fn view(area: Rectangle<i32, Logical>, output: WeakOutput, keyboard: bool) -> SnapPickerView {
        let padding = 8;
        let gap = 8;
        let card_width = ((area.size.w - 2 * padding - 2 * gap) / 3).min(104);
        let card_height = (area.size.h - 4 * padding).min(62);
        let panel_size = (
            card_width * 3 + gap * 2 + padding * 2,
            card_height + padding * 2,
        );
        let panel = Rectangle::new(
            area.loc + Point::from(((area.size.w - panel_size.0) / 2, padding)),
            panel_size.into(),
        );
        let groups: Vec<_> = (0..3)
            .map(|column| {
                Rectangle::new(
                    panel.loc + Point::from((padding + column * (card_width + gap), padding)),
                    (card_width, card_height).into(),
                )
            })
            .collect();
        let cells = TEMPLATES
            .iter()
            .zip(groups.iter().copied())
            .flat_map(|(template, card)| {
                template.iter().map(move |&part| {
                    let mut tile = cell(card, part);
                    tile.loc += Point::from((2, 2));
                    tile.size -= (4, 4).into();
                    SnapCell {
                        tile,
                        destination: None,
                    }
                })
            })
            .collect();
        SnapPickerView {
            output,
            panel,
            groups,
            cells,
            selected: None,
            keyboard,
        }
    }

    fn update_limits(&mut self, window: &Window) -> bool {
        let constraints = window.size_constraints();
        let mut changed = false;
        for (option, &bounds) in self
            .view
            .cells
            .iter_mut()
            .zip(TEMPLATES.iter().flat_map(|card| card.iter()))
        {
            let destination = cell(self.area, bounds);
            let allowed = (constraints.constrain(destination.size) == destination.size)
                .then_some(destination);
            changed |= option.destination != allowed;
            option.destination = allowed;
        }
        changed
    }
}

fn eligible(window: &Window) -> bool {
    window.location().is_some()
        && window.tiled_geometry().is_none()
        && window.mode() == WindowMode::Normal
        && !window.is_minimized()
        && !window.is_changing_mode()
}

fn picker(server: &WaylandServer, id: &WindowId, keyboard: bool) -> Result<Picker, OperationError> {
    let window = server.window(id).ok_or(OperationError::StaleTarget)?;
    if !eligible(window) {
        return Err(OperationError::Unsupported);
    }
    let output = window.output_identity().ok_or(OperationError::NoOutput)?;
    let area =
        super::window_work_area(&server.layout_view(), window).ok_or(OperationError::NoOutput)?;
    if area.size.w < 96 || area.size.h < 64 {
        return Err(OperationError::Unsupported);
    }
    let mut picker = Picker {
        mapping: window.mapping().ok_or(OperationError::StaleTarget)?,
        area,
        view: Picker::view(area, output, keyboard),
    };
    picker.update_limits(window);
    Ok(picker)
}

fn hit(view: &SnapPickerView, point: Point<f64, Logical>) -> Option<usize> {
    view.cells
        .iter()
        .position(|cell| cell.destination.is_some() && cell.tile.to_f64().contains(point))
}

fn apply(server: &mut WaylandServer, target: Picker, destination: Rectangle<i32, Logical>) -> bool {
    let result = server.place_floating_snap(&target.view.output, target.mapping, destination);
    match result {
        Ok(_) => true,
        Err(error) => {
            log::debug!(target: "afar::layout", "Snap placement rejected: {error}");
            false
        }
    }
}

impl Snap {
    pub fn show(
        &mut self,
        server: &mut WaylandServer,
        target: &WindowId,
        shortcuts: &Shortcuts,
    ) -> Result<OperationOutcome, OperationError> {
        if server.session_locked() {
            return Err(OperationError::Locked);
        }
        if !server.input_active() {
            return Err(OperationError::Inactive);
        }
        if server.keyboard_focus() != Some(target) {
            return Err(OperationError::BlockedTarget);
        }
        if server.window_interacting()
            || server.pointer_grabbed()
            || server.touch_grabbed()
            || server.keyboard_handoff_pending()
            || server.keyboard_shortcuts_inhibited()
        {
            return Err(OperationError::Busy);
        }
        let mut candidate = picker(server, target, true)?;
        let Some(selected) = candidate
            .view
            .cells
            .iter()
            .position(|cell| cell.destination.is_some())
        else {
            return Err(OperationError::Unsupported);
        };
        if self
            .picker
            .as_ref()
            .is_some_and(|p| p.view.keyboard && p.mapping == candidate.mapping)
        {
            return Ok(OperationOutcome::Unchanged);
        }
        candidate.view.selected = Some(selected);
        server.set_snap_picker(Some(candidate.view.clone()));
        self.picker = Some(candidate);
        shortcuts.set_snap_picker(true);
        Ok(OperationOutcome::Applied)
    }

    pub fn refresh(&mut self, server: &mut WaylandServer, shortcuts: &Shortcuts) -> bool {
        let Some(picker) = self.picker.as_mut().filter(|picker| picker.view.keyboard) else {
            return false;
        };
        if !server.input_active()
            || server.session_locked()
            || server.keyboard_focus() != Some(picker.mapping.id())
            || server.window_interacting()
            || server.pointer_grabbed()
            || server.touch_grabbed()
            || server.keyboard_handoff_pending()
            || server.keyboard_shortcuts_inhibited()
        {
            return self.clear(server, shortcuts);
        }
        let Some(window) = picker.window(server) else {
            return self.clear(server, shortcuts);
        };
        if picker.update_limits(window) {
            if picker
                .view
                .selected
                .is_none_or(|index| picker.view.cells[index].destination.is_none())
            {
                picker.view.selected = picker
                    .view
                    .cells
                    .iter()
                    .position(|cell| cell.destination.is_some());
                if picker.view.selected.is_none() {
                    return self.clear(server, shortcuts);
                }
            }
            return server.set_snap_picker(Some(picker.view.clone()));
        }
        false
    }

    fn clear(&mut self, server: &mut WaylandServer, shortcuts: &Shortcuts) -> bool {
        if self.picker.take().is_none() {
            return false;
        }
        shortcuts.set_snap_picker(false);
        server.set_snap_picker(None);
        true
    }

    pub fn track_drag(&mut self, server: &mut WaylandServer, shortcuts: &Shortcuts) -> bool {
        if self
            .picker
            .as_ref()
            .is_some_and(|picker| picker.view.keyboard)
        {
            return false;
        }
        let Some(drag) = server.window_pointer_move() else {
            return self.clear(server, shortcuts);
        };
        let delta = drag.location - drag.start;
        let mut candidate = self
            .picker
            .take()
            .filter(|picker| picker.mapping == drag.mapping());
        let entered = candidate.is_none();
        if candidate.is_none()
            && delta.x.abs().max(delta.y.abs()) >= 8.
            && let Some(identity) = server
                .window(&drag.window)
                .and_then(Window::output_identity)
            && let Some((_, output)) = server.outputs().find(|(o, _)| o.downgrade() == identity)
            && output.bounds().contains(drag.location)
            && drag.location.y < output.bounds().loc.y + 12.
        {
            candidate = picker(server, &drag.window, false).ok();
        }
        let Some(mut picker) = candidate else {
            return server.set_snap_picker(None);
        };
        let Some(window) = picker.window(server) else {
            return server.set_snap_picker(None);
        };
        if drag.location.y > f64::from(picker.view.panel.loc.y + picker.view.panel.size.h + 12) {
            return server.set_snap_picker(None);
        }
        let limits_changed = picker.update_limits(window);
        let selected = hit(&picker.view, drag.location);
        let changed = entered || limits_changed || selected != picker.view.selected;
        picker.view.selected = selected;
        let changed = changed && server.set_snap_picker(Some(picker.view.clone()));
        self.picker = Some(picker);
        changed
    }

    pub fn drop(&mut self, server: &mut WaylandServer, drop: &WindowMove) -> bool {
        let Some(mut picker) = self.picker.take_if(|picker| !picker.view.keyboard) else {
            return false;
        };
        server.set_snap_picker(None);
        if picker.mapping != drop.mapping() {
            return false;
        }
        let Some(window) = picker.window(server) else {
            return false;
        };
        picker.update_limits(window);
        let view = &picker.view;
        let Some(destination) =
            hit(view, drop.location).and_then(|index| view.cells[index].destination)
        else {
            return false;
        };
        apply(server, picker, destination)
    }

    pub fn key(&mut self, server: &mut WaylandServer, key: Key, shortcuts: &Shortcuts) -> bool {
        let Some(picker) = self.picker.as_mut().filter(|picker| picker.view.keyboard) else {
            return false;
        };
        let view = &mut picker.view;
        let selected = view.selected.unwrap();
        let destination = view.cells[selected].destination;
        match key {
            Key::Cancel => self.clear(server, shortcuts),
            Key::Confirm => self.confirm(server, shortcuts, destination),
            Key::Move(direction) => {
                let center = |cell: &SnapCell| cell.tile.loc + (cell.tile.size / 2).to_point();
                let origin = center(&view.cells[selected]);
                let next = view
                    .cells
                    .iter()
                    .enumerate()
                    .filter_map(|(index, cell)| {
                        cell.destination?;
                        let delta = center(cell) - origin;
                        let (forward, lateral) = match direction {
                            Direction::Left => (-delta.x, delta.y),
                            Direction::Right => (delta.x, delta.y),
                            Direction::Up => (-delta.y, delta.x),
                            Direction::Down => (delta.y, delta.x),
                        };
                        (forward > 0)
                            .then_some((i64::from(forward) + i64::from(lateral.abs()) * 2, index))
                    })
                    .min()
                    .map(|(_, index)| index);
                if let Some(next) = next {
                    view.selected = Some(next);
                    return server.set_snap_picker(Some(view.clone()));
                }
                false
            }
        }
    }

    pub fn press(&mut self, server: &mut WaylandServer, shortcuts: &Shortcuts) -> bool {
        let Some((point, button)) = server.take_snap_picker_press() else {
            return false;
        };
        let Some(view) = self.picker.as_ref().map(|picker| &picker.view) else {
            return false;
        };
        if !view.panel.to_f64().contains(point) {
            return self.clear(server, shortcuts);
        }
        if button == 0x110
            && let Some(index) = hit(view, point)
        {
            return self.confirm(server, shortcuts, view.cells[index].destination);
        }
        false
    }

    fn confirm(
        &mut self,
        server: &mut WaylandServer,
        shortcuts: &Shortcuts,
        destination: Option<Rectangle<i32, Logical>>,
    ) -> bool {
        let picker = self.picker.take().unwrap();
        shortcuts.set_snap_picker(false);
        server.set_snap_picker(None);
        if let Some(destination) = destination {
            apply(server, picker, destination);
        }
        true
    }
}
