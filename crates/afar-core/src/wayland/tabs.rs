use std::{cell::OnceCell, collections::HashMap};

use smithay::{
    backend::{
        input::InputTime,
        renderer::element::{
            Kind,
            memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
        },
    },
    output::WeakOutput,
    utils::{Logical, Point, Rectangle, Scale},
};

use super::{
    SceneElement, State, WaylandServer, Window, WindowId, WindowMapping, WindowOperation,
    appearance::AppearanceRenderer,
};

mod badge;

#[derive(PartialEq, Eq)]
pub struct WindowTabGroup {
    pub members: Vec<WindowMapping>,
    pub selected: usize,
}

impl WindowTabGroup {
    pub const WIDTH: i32 = badge::ACTIVE_WIDTH + 8;
}

pub(super) struct Group {
    layout: WindowTabGroup,
    badges: Vec<[OnceCell<MemoryRenderBuffer>; 2]>,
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
                    let badges = (0..layout.members.len())
                        .map(|_| Default::default())
                        .collect();
                    Group { layout, badges }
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
    pub(super) fn set_hovered_tab_strip(&mut self, window: Option<WindowId>) {
        if self.hovered_tab_strip != window {
            self.hovered_tab_strip = window;
            self.output_update = true;
        }
    }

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

struct Rail {
    center_x: f64,
    top: f64,
    first: usize,
    count: usize,
    height: i32,
}

impl Rail {
    const GAP: i32 = 6;

    fn new(area: Rectangle<f64, Logical>, total: usize, selected: usize) -> Self {
        let height = badge::HEIGHT.min(area.size.h.floor().max(1.0) as i32);
        let stride = f64::from(height + Self::GAP);
        let count = (((area.size.h + f64::from(Self::GAP)) / stride) as usize).clamp(1, total);
        let first = selected.saturating_sub(count / 2).min(total - count);
        let stack = count as f64 * stride - f64::from(Self::GAP);
        Self {
            center_x: area.loc.x + area.size.w / 2.0,
            top: area.loc.y + (area.size.h - stack) / 2.0,
            first,
            count,
            height,
        }
    }

    fn rect(&self, index: usize, selected: bool) -> Rectangle<f64, Logical> {
        let y = self.top + (index - self.first) as f64 * f64::from(self.height + Self::GAP);
        let width = (badge::width(selected) - badge::HEIGHT + self.height).max(1);
        Rectangle::new(
            (self.center_x - f64::from(width) / 2.0, y).into(),
            (f64::from(width), f64::from(self.height)).into(),
        )
    }

    fn range(&self) -> std::ops::Range<usize> {
        self.first..self.first + self.count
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
        let rail = Rail::new(area, self.layout.members.len(), self.layout.selected);
        rail.range()
            .find(|&index| {
                let rect = rail.rect(index, index == self.layout.selected);
                super::appearance::Shape::contains(rect, badge::HEIGHT as u32, point)
            })
            .map(|index| &self.layout.members[index])
    }

    pub(super) fn append_elements<R: AppearanceRenderer>(
        &self,
        renderer: &mut R,
        elements: &mut Vec<SceneElement<R>>,
        area: Rectangle<f64, Logical>,
        origin: Point<i32, Logical>,
        scale: Scale<f64>,
    ) -> Result<(), R::Error>
    where
        R::TextureId: Send + Clone,
    {
        let rail = Rail::new(area, self.layout.members.len(), self.layout.selected);
        for index in rail.range() {
            let selected = index == self.layout.selected;
            let rect = rail.rect(index, selected);
            let badge = self.badges[index][usize::from(selected)]
                .get_or_init(|| badge::rasterize(index + 1, selected));
            let icon = MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                (rect.loc - origin.to_f64()).to_physical(scale),
                badge,
                None,
                Some(Rectangle::from_size(
                    (f64::from(badge::width(selected)), f64::from(badge::HEIGHT)).into(),
                )),
                Some(rect.size.to_i32_round()),
                Kind::Unspecified,
            )?;
            elements.push(SceneElement::Decoration(icon));
        }
        Ok(())
    }
}
