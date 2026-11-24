use std::collections::HashMap;

use smithay::{
    backend::{
        input::InputTime,
        renderer::{
            element::{Id, Kind, solid::SolidColorRenderElement},
            utils::CommitCounter,
        },
    },
    output::WeakOutput,
    utils::{Logical, Point, Rectangle, Scale},
};

use super::{State, WaylandServer, Window, WindowId, WindowMapping, WindowOperation};

#[derive(PartialEq, Eq)]
pub struct WindowTabGroup {
    pub members: Vec<WindowMapping>,
    pub selected: usize,
}

impl WindowTabGroup {
    pub const WIDTH: i32 = 12;
}

pub(super) struct Group {
    layout: WindowTabGroup,
    elements: Vec<(Id, Id)>,
}

#[derive(Default)]
pub(super) struct OutputTabs {
    groups: Vec<Group>,
    by_window: HashMap<WindowId, (usize, usize)>,
}

impl WaylandServer {
    pub fn set_window_tabs(&mut self, output: &WeakOutput, groups: Vec<WindowTabGroup>) {
        self.state
            .tabs
            .retain(|head, _| self.state.outputs.get(head).is_some());
        if groups.is_empty() {
            if self.state.tabs.remove(output).is_none() {
                return;
            }
        } else {
            let current = self.state.tabs.entry(output.clone()).or_default();
            if current.groups.iter().map(|group| &group.layout).eq(&groups) {
                return;
            }
            let mut by_window = HashMap::new();
            let groups = groups
                .into_iter()
                .enumerate()
                .map(|(index, layout)| {
                    for (member, mapping) in layout.members.iter().enumerate() {
                        by_window.insert(mapping.id().clone(), (index, member));
                    }
                    let elements = (0..layout.members.len())
                        .map(|_| (Id::new(), Id::new()))
                        .collect();
                    Group { layout, elements }
                })
                .collect();
            *current = OutputTabs { groups, by_window };
        }
        self.state.tabs_changed();
    }

    pub fn clear_window_tabs(&mut self) {
        if !self.state.tabs.is_empty() {
            self.state.tabs.clear();
            self.state.tabs_changed();
        }
    }

    pub fn window_tab_press(&mut self, button: u32) -> bool {
        if self.state.tabs.is_empty()
            || !self.input_active()
            || self.session_locked()
            || self.pointer_grabbed()
        {
            return false;
        }
        let Some(target) = self
            .cursor_position()
            .and_then(|point| self.state.tab_under(point))
        else {
            return false;
        };
        if button == 0x110 {
            self.state.notify_activity();
            if self
                .window(target.id())
                .is_some_and(|window| window.matches_mapping(&target))
                && let Err(error) =
                    self.execute_window_operation(target.id(), WindowOperation::Focus)
            {
                log::debug!(target: "afar::layout", "Could not activate a window tab: {error}");
            }
        }
        true
    }
}

impl State {
    fn tabs_changed(&mut self) {
        self.output_update = true;
        self.refresh_window_suspensions();
        self.refresh_pointer(InputTime::now());
    }

    fn tab_group(&self, window: &Window) -> Option<(&Group, usize)> {
        if self.tabs.is_empty()
            || window.is_minimized()
            || !window.accepts_normal_operation()
            || window.scrolling_origin().is_none()
        {
            return None;
        }
        let output = self.tabs.get(&window.output_identity()?)?;
        let &(index, member) = output.by_window.get(window.id())?;
        let group = &output.groups[index];
        window
            .matches_mapping(&group.layout.members[member])
            .then_some((group, member))
    }

    pub(super) fn tab_focus_replacement(&self, window: &Window) -> Option<WindowId> {
        let focused = self.window(self.focused_window()?)?;
        if self.window_branch_root(focused).id() != window.id() {
            return None;
        }
        let (group, index) = self.tab_group(window)?;
        let output = &window.output;
        group.layout.members[index + 1..]
            .iter()
            .chain(group.layout.members[..index].iter().rev())
            .find_map(|mapping| {
                let window = self.window(mapping.id())?;
                (window.matches_mapping(mapping)
                    && &window.output == output
                    && !window.is_minimized()
                    && window.accepts_normal_operation()
                    && window.scrolling_origin().is_some())
                .then(|| window.id().clone())
            })
    }

    pub(super) fn select_tab(&mut self, focus: &WindowId) {
        let Some(window) = self.window(focus) else {
            return;
        };
        let root = self.window_branch_root(window);
        let Some((group, index)) = self.tab_group(root) else {
            return;
        };
        if group.layout.selected != index {
            let output = root.output_identity().unwrap();
            let root = root.id().clone();
            let tabs = self.tabs.get_mut(&output).unwrap();
            tabs.groups[tabs.by_window[&root].0].layout.selected = index;
            self.tabs_changed();
        }
    }

    pub(super) fn tab_hidden<'a>(&'a self, mut window: &'a Window) -> bool {
        if self.tabs.is_empty() {
            return false;
        }
        while let Some(parent) = window.parent() {
            let Some(ancestor) = self.window(parent) else {
                return false;
            };
            window = ancestor;
        }
        self.tab_group(window)
            .is_some_and(|(group, member)| member != group.layout.selected)
    }

    pub(super) fn tab_strip(&self, window: &Window) -> Option<(&Group, Rectangle<f64, Logical>)> {
        let (group, member) = self.tab_group(window)?;
        if member != group.layout.selected {
            return None;
        }
        let geometry = window.appearance_rect()?;
        let width = f64::from(WindowTabGroup::WIDTH);
        Some((
            group,
            Rectangle::new(
                (geometry.loc.x - width, geometry.loc.y).into(),
                (width, geometry.size.h).into(),
            ),
        ))
    }
}

impl Group {
    pub(super) fn tab_at(
        &self,
        area: Rectangle<f64, Logical>,
        point: Point<f64, Logical>,
    ) -> Option<&WindowMapping> {
        if !area.contains(point) {
            return None;
        }
        let fraction = (point.y - area.loc.y) / area.size.h;
        self.layout
            .members
            .get((fraction * self.layout.members.len() as f64) as usize)
    }

    pub(super) fn elements(
        &self,
        area: Rectangle<f64, Logical>,
        origin: Point<i32, Logical>,
        scale: Scale<f64>,
    ) -> impl Iterator<Item = SolidColorRenderElement> + '_ {
        let height = area.size.h / self.elements.len() as f64;
        let gap = (height / 4.0).min(2.0);
        self.elements
            .iter()
            .enumerate()
            .map(move |(index, (idle, active))| {
                let offset = area.loc - origin.to_f64();
                let top = offset.y + index as f64 * height;
                let rect = Rectangle::<f64, Logical>::new(
                    (offset.x + 2.0, top + gap / 2.0).into(),
                    (area.size.w - 4.0, height - gap).into(),
                )
                .to_physical_precise_round(scale);
                let (id, color) = if index == self.layout.selected {
                    (active, [0.77, 0.61, 1.0, 1.0])
                } else {
                    (idle, [0.25, 0.24, 0.31, 1.0])
                };
                SolidColorRenderElement::new(
                    id.clone(),
                    rect,
                    CommitCounter::default(),
                    color,
                    Kind::Unspecified,
                )
            })
    }
}
