use smithay::{
    backend::input::InputTime,
    output::WeakOutput,
    utils::{Physical, Size},
};

use super::{
    ObjectId, OperationError, OperationOutcome, State, WaylandServer, Window, WindowId,
    WindowMapping, scene::window_in_branch,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SpaceId(u64);

impl SpaceId {
    pub fn raw(self) -> u64 {
        self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpaceKind {
    Interactive,
    Agent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceInfo {
    pub id: SpaceId,
    pub kind: SpaceKind,
    pub name: String,
    pub slot: Option<u32>,
    pub active: bool,
    pub window_count: usize,
}

struct Space {
    id: SpaceId,
    kind: SpaceKind,
    name: String,
    slot: Option<u32>,
    last_focus: Option<WindowMapping>,
}

pub(super) struct Spaces {
    next_id: u64,
    spaces: Vec<Space>,
    active: SpaceId,
    generation: u64,
}

impl Spaces {
    pub(super) fn new() -> Self {
        let initial = SpaceId(1);
        Self {
            next_id: 2,
            spaces: vec![Space {
                id: initial,
                kind: SpaceKind::Interactive,
                name: "1".into(),
                slot: Some(1),
                last_focus: None,
            }],
            active: initial,
            generation: 1,
        }
    }

    pub(super) fn generation(&self) -> u64 {
        self.generation
    }

    fn bump(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }

    pub(super) fn active(&self) -> SpaceId {
        self.active
    }

    pub(super) fn contains(&self, id: SpaceId) -> bool {
        self.spaces.iter().any(|space| space.id == id)
    }

    pub(super) fn order_key(&self, id: SpaceId) -> (u32, u64) {
        self.get(id).map_or((u32::MAX, id.raw()), |space| {
            (space.slot.unwrap_or(u32::MAX), space.id.raw())
        })
    }

    pub(super) fn kind(&self, id: SpaceId) -> Option<SpaceKind> {
        self.spaces
            .iter()
            .find(|space| space.id == id)
            .map(|space| space.kind)
    }

    pub(super) fn is_agent(&self, id: SpaceId) -> bool {
        self.kind(id) == Some(SpaceKind::Agent)
    }

    pub(super) fn first_interactive(&self) -> Option<SpaceId> {
        self.spaces
            .iter()
            .filter(|space| space.kind == SpaceKind::Interactive)
            .min_by_key(|space| space.slot.unwrap_or(u32::MAX))
            .map(|space| space.id)
    }

    fn get(&self, id: SpaceId) -> Option<&Space> {
        self.spaces.iter().find(|space| space.id == id)
    }

    fn get_mut(&mut self, id: SpaceId) -> Option<&mut Space> {
        self.spaces.iter_mut().find(|space| space.id == id)
    }

    pub(super) fn next_unused_interactive_slot(&self) -> Option<u32> {
        (1..=9).find(|slot| {
            !self
                .spaces
                .iter()
                .any(|space| space.kind == SpaceKind::Interactive && space.slot == Some(*slot))
        })
    }

    pub(super) fn ensure_interactive_slot(&mut self, slot: u32) -> Option<SpaceId> {
        if !(1..=9).contains(&slot) {
            return None;
        }
        if let Some(existing) = self
            .spaces
            .iter()
            .find(|space| space.kind == SpaceKind::Interactive && space.slot == Some(slot))
        {
            return Some(existing.id);
        }
        let id = SpaceId(self.next_id);
        self.next_id = self.next_id.checked_add(1).expect("space id exhausted");
        self.spaces.push(Space {
            id,
            kind: SpaceKind::Interactive,
            name: slot.to_string(),
            slot: Some(slot),
            last_focus: None,
        });
        self.bump();
        Some(id)
    }

    pub(super) fn step_interactive(
        &mut self,
        previous: bool,
        active_has_windows: bool,
    ) -> Option<SpaceId> {
        let mut interactive: Vec<(u32, SpaceId)> = self
            .spaces
            .iter()
            .filter_map(|space| {
                (space.kind == SpaceKind::Interactive)
                    .then(|| space.slot.map(|slot| (slot, space.id)))
                    .flatten()
            })
            .collect();
        interactive.sort_by_key(|(slot, _)| *slot);

        let Some(pos) = interactive.iter().position(|(_, id)| *id == self.active) else {
            return interactive.first().map(|(_, id)| *id);
        };

        if previous {
            pos.checked_sub(1).map(|idx| interactive[idx].1)
        } else if pos + 1 < interactive.len() {
            Some(interactive[pos + 1].1)
        } else {
            let cur_slot = interactive[pos].0;
            if cur_slot < 9 && active_has_windows {
                self.ensure_interactive_slot(cur_slot + 1)
            } else {
                None
            }
        }
    }

    pub(super) fn create_agent(&mut self, name: impl Into<String>) -> SpaceId {
        let id = SpaceId(self.next_id);
        self.next_id = self.next_id.checked_add(1).expect("space id exhausted");
        self.spaces.push(Space {
            id,
            kind: SpaceKind::Agent,
            name: name.into(),
            slot: None,
            last_focus: None,
        });
        self.bump();
        id
    }

    pub(super) fn remove_empty(&mut self, id: SpaceId, has_windows: bool) -> bool {
        if id == self.active || has_windows {
            return false;
        }
        if self.kind(id) == Some(SpaceKind::Interactive)
            && self
                .spaces
                .iter()
                .filter(|space| space.kind == SpaceKind::Interactive)
                .count()
                <= 1
        {
            return false;
        }
        let before = self.spaces.len();
        self.spaces.retain(|space| space.id != id);
        let removed = self.spaces.len() != before;
        if removed {
            self.bump();
        }
        removed
    }
}

impl WaylandServer {
    pub fn active_space(&self) -> SpaceId {
        self.state.spaces.active()
    }

    pub fn spaces(&self) -> Vec<SpaceInfo> {
        self.state
            .spaces
            .spaces
            .iter()
            .map(|space| self.state.space_info(space))
            .collect()
    }

    pub fn space(&self, id: SpaceId) -> Option<SpaceInfo> {
        self.state
            .spaces
            .get(id)
            .map(|space| self.state.space_info(space))
    }

    pub fn ensure_interactive_space(&mut self, slot: u32) -> Option<SpaceId> {
        self.state.spaces.ensure_interactive_slot(slot)
    }

    pub fn step_interactive_space(&mut self, previous: bool) -> Option<SpaceId> {
        let active = self.state.spaces.active();
        let active_has_windows = self
            .state
            .windows
            .values()
            .any(|window| window.mapped && window.space == active);
        self.state
            .spaces
            .step_interactive(previous, active_has_windows)
    }

    pub fn create_agent_space(&mut self, name: impl Into<String>) -> SpaceId {
        self.create_agent_space_with_output(name, (1280, 720).into(), 1.0)
    }

    pub fn create_agent_space_with_output(
        &mut self,
        name: impl Into<String>,
        size: Size<i32, Physical>,
        scale: f64,
    ) -> SpaceId {
        self.create_agent_space_with_refresh(
            name,
            size,
            scale,
            super::agent_space::DEFAULT_AGENT_REFRESH_MILLIHERTZ,
        )
    }

    pub fn create_agent_space_with_refresh(
        &mut self,
        name: impl Into<String>,
        size: Size<i32, Physical>,
        scale: f64,
        refresh_millihertz: i32,
    ) -> SpaceId {
        let id = self.state.spaces.create_agent(name);
        self.state.agent_spaces.create_runtime(
            &mut self.state.seats,
            id,
            size,
            scale,
            refresh_millihertz,
            self.state.keyboard_repeat,
        );
        id
    }

    pub fn remove_empty_space(&mut self, id: SpaceId) -> bool {
        if self.state.spaces.is_agent(id) {
            let has_windows = self
                .state
                .windows
                .values()
                .any(|window| window.mapped && window.space == id);
            if has_windows || id == self.state.spaces.active() {
                return false;
            }
            return self.destroy_agent_space(id);
        }
        self.state.remove_empty_interactive_space(id)
    }

    pub fn switch_space(&mut self, target: SpaceId) -> bool {
        self.state.switch_space(target)
    }

    pub fn move_window_to_space(&mut self, id: &WindowId, target: SpaceId) -> bool {
        self.state.move_window_to_space(id, target)
    }

    pub fn window_sticky(&self, id: &WindowId) -> bool {
        !self.state.sticky_windows.is_empty()
            && self.window(id).is_some_and(|window| {
                self.state
                    .sticky_windows
                    .contains(&self.state.window_branch_root(window).id)
            })
    }

    pub fn set_window_sticky(
        &mut self,
        id: &WindowId,
        enabled: Option<bool>,
    ) -> Result<OperationOutcome, OperationError> {
        self.state.set_window_sticky(id, enabled)
    }

    pub fn window_scratchpad(&self, id: &WindowId) -> Option<&str> {
        self.window(id)
            .and_then(|window| self.state.window_scratchpad_name(window))
    }

    pub fn window_scratchpad_hidden(&self, id: &WindowId) -> bool {
        self.window(id)
            .is_some_and(|window| self.state.window_scratchpad_hidden(window))
    }

    pub fn active_scratchpad(&self) -> Option<&str> {
        self.state.active_scratchpad.as_deref()
    }

    pub fn set_window_scratchpad(
        &mut self,
        id: &WindowId,
        name: Option<&str>,
    ) -> Result<OperationOutcome, OperationError> {
        self.state.set_window_scratchpad(id, name)
    }

    pub fn toggle_window_scratchpad(
        &mut self,
        id: &WindowId,
        name: &str,
    ) -> Result<OperationOutcome, OperationError> {
        let already = self.window_scratchpad(id) == Some(name);
        self.state
            .set_window_scratchpad(id, (!already).then_some(name))
    }

    pub fn toggle_scratchpad(&mut self, name: &str) -> bool {
        self.state.toggle_scratchpad(name)
    }

    pub fn hide_scratchpad(&mut self) -> bool {
        self.state.hide_scratchpad()
    }
}

impl State {
    pub(super) fn interactive_spaces(&self) -> Vec<SpaceInfo> {
        let mut spaces: Vec<_> = self
            .spaces
            .spaces
            .iter()
            .filter(|space| space.kind == SpaceKind::Interactive)
            .map(|space| self.space_info(space))
            .collect();
        spaces.sort_by_key(|space| (space.slot.unwrap_or(u32::MAX), space.id.raw()));
        spaces
    }

    pub(super) fn remove_empty_interactive_space(&mut self, id: SpaceId) -> bool {
        if self.spaces.kind(id) != Some(SpaceKind::Interactive) {
            return false;
        }
        let has_windows = self.windows.values().any(|window| {
            window.mapped && window.space == id && !self.window_scratchpad_hidden(window)
        });
        if has_windows {
            return false;
        }
        if self.spaces.remove_empty(id, false) {
            let active = self.spaces.active();
            let orphaned_roots: Vec<_> = self
                .windows
                .values()
                .filter(|window| window.parent.is_none() && window.space == id)
                .map(|window| window.id.surface.clone())
                .collect();
            for root in orphaned_roots {
                self.set_branch_space(&root, active);
            }
            self.placement_update = true;
            true
        } else {
            false
        }
    }

    fn space_info(&self, space: &Space) -> SpaceInfo {
        let window_count = self
            .windows
            .values()
            .filter(|window| {
                window.mapped && window.space == space.id && !self.window_scratchpad_hidden(window)
            })
            .count();
        SpaceInfo {
            id: space.id,
            kind: space.kind,
            name: space.name.clone(),
            slot: space.slot,
            active: space.id == self.spaces.active(),
            window_count,
        }
    }

    pub(super) fn window_is_sticky(&self, surface: &ObjectId) -> bool {
        !self.sticky_windows.is_empty()
            && self.windows.get(surface).is_some_and(|window| {
                self.sticky_windows
                    .contains(&self.window_branch_root(window).id)
            })
    }

    pub(super) fn window_scratchpad_name(&self, window: &Window) -> Option<&str> {
        if self.scratchpad_windows.is_empty() {
            return None;
        }
        self.scratchpad_windows
            .get(&self.window_branch_root(window).id)
            .map(String::as_str)
    }

    pub(super) fn window_in_active_scratchpad(&self, window: &Window) -> bool {
        let Some(active) = self.active_scratchpad.as_deref() else {
            return false;
        };
        self.window_scratchpad_name(window) == Some(active)
    }

    pub(super) fn window_scratchpad_hidden(&self, window: &Window) -> bool {
        let Some(pad) = self.window_scratchpad_name(window) else {
            return false;
        };
        self.active_scratchpad.as_deref() != Some(pad)
    }

    fn window_follows_interactive_space(&self, window: &Window) -> bool {
        self.window_is_sticky(&window.id.surface) || self.window_in_active_scratchpad(window)
    }

    pub(super) fn cleanup_sticky_and_scratchpad(&mut self, id: &WindowId) -> bool {
        let was_sticky = self.sticky_windows.remove(id);
        let removed_pad = self.scratchpad_windows.remove(id);
        let was_scratchpad = removed_pad.is_some();
        if let Some(pad) = removed_pad
            && self.active_scratchpad.as_deref() == Some(pad.as_str())
            && !self.has_mapped_scratchpad_windows(&pad)
        {
            self.active_scratchpad = None;
        }
        if was_sticky || was_scratchpad {
            self.workspaces.mark_dirty();
        }
        was_sticky || was_scratchpad
    }

    fn has_mapped_scratchpad_windows(&self, name: &str) -> bool {
        self.scratchpad_windows.iter().any(|(id, pad)| {
            pad == name
                && self
                    .windows
                    .get(&id.surface)
                    .is_some_and(|window| window.mapped)
        })
    }

    fn dismiss_branch_popups(&mut self, root: &ObjectId) {
        let surfaces: Vec<_> = self
            .windows
            .values()
            .filter(|window| window_in_branch(&self.windows, &window.id, root))
            .map(|window| window.id.surface.clone())
            .collect();
        for surface in surfaces {
            self.dismiss_root_popups(&surface);
        }
    }

    pub(super) fn set_window_sticky(
        &mut self,
        target: &WindowId,
        requested: Option<bool>,
    ) -> Result<OperationOutcome, OperationError> {
        if self.session_lock.active() {
            return Err(OperationError::Locked);
        }
        if self.input_activity != super::InputActivity::Enabled {
            return Err(OperationError::Inactive);
        }
        let Some(window) = self.window(target).filter(|window| window.mapped) else {
            return Err(OperationError::StaleTarget);
        };
        let root = self.window_branch_root(window);
        if self.spaces.is_agent(root.space)
            || [window, root]
                .into_iter()
                .any(|w| w.x11().is_some_and(|x11| x11.is_override_redirect()))
        {
            return Err(OperationError::Unsupported);
        }
        let root_id = root.id.clone();
        let previous = self.sticky_windows.contains(&root_id);
        let next = requested.unwrap_or(!previous);
        if next == previous {
            return Ok(OperationOutcome::Unchanged);
        }
        if next {
            if let Some(pad) = self.scratchpad_windows.remove(&root_id)
                && self.active_scratchpad.as_deref() == Some(pad.as_str())
                && !self.has_mapped_scratchpad_windows(&pad)
            {
                self.active_scratchpad = None;
            }
            self.sticky_windows.insert(root_id.clone());
            let active = self.spaces.active();
            if self.spaces.kind(active) == Some(SpaceKind::Interactive)
                && self.windows[&root_id.surface].space != active
            {
                self.set_branch_space(&root_id.surface, active);
            }
        } else {
            self.sticky_windows.remove(&root_id);
        }
        self.refresh_window_suspensions();
        self.refresh_stacking_order();
        self.refresh_pointer(InputTime::now());
        self.output_update = true;
        self.placement_update = true;
        Ok(OperationOutcome::Applied)
    }

    pub(super) fn set_window_scratchpad(
        &mut self,
        target: &WindowId,
        name: Option<&str>,
    ) -> Result<OperationOutcome, OperationError> {
        if self.session_lock.active() {
            return Err(OperationError::Locked);
        }
        if self.input_activity != super::InputActivity::Enabled {
            return Err(OperationError::Inactive);
        }
        if name.is_some_and(str::is_empty) {
            return Err(OperationError::Unsupported);
        }
        let Some(window) = self.window(target).filter(|window| window.mapped) else {
            return Err(OperationError::StaleTarget);
        };
        let root = self.window_branch_root(window);
        if self.spaces.is_agent(root.space)
            || [window, root]
                .into_iter()
                .any(|w| w.x11().is_some_and(|x11| x11.is_override_redirect()))
        {
            return Err(OperationError::Unsupported);
        }
        let root_id = root.id.clone();
        if self
            .interaction
            .as_ref()
            .is_some_and(|interaction| window_in_branch(&self.windows, &interaction.window, &root_id.surface))
        {
            return Err(OperationError::Busy);
        }
        let current = self.scratchpad_windows.get(&root_id).map(String::as_str);
        if current == name {
            return Ok(OperationOutcome::Unchanged);
        }
        let previous = self.scratchpad_windows.remove(&root_id);
        if let Some(pad) = name {
            self.sticky_windows.remove(&root_id);
            self.scratchpad_windows.insert(root_id.clone(), pad.to_owned());
            if self.active_scratchpad.as_deref() == Some(pad) {
                let active = self.spaces.active();
                if self.spaces.kind(active) == Some(SpaceKind::Interactive)
                    && self.windows[&root_id.surface].space != active
                {
                    self.set_branch_space(&root_id.surface, active);
                }
            } else {
                self.dismiss_branch_popups(&root_id.surface);
                let focused_in_branch = self
                    .focused_window()
                    .is_some_and(|focused| window_in_branch(&self.windows, focused, &root_id.surface));
                if focused_in_branch {
                    let replacement = self.fallback_active_space_focus();
                    self.focus_keyboard_target(replacement);
                }
            }
        } else {
            let active = self.spaces.active();
            if self.spaces.kind(active) == Some(SpaceKind::Interactive)
                && self.windows[&root_id.surface].space != active
            {
                self.set_branch_space(&root_id.surface, active);
            }
        }
        if let Some(old_pad) = previous
            && self.active_scratchpad.as_deref() == Some(old_pad.as_str())
            && !self.has_mapped_scratchpad_windows(&old_pad)
        {
            self.active_scratchpad = None;
        }
        self.workspaces.mark_dirty();
        self.refresh_window_suspensions();
        self.refresh_stacking_order();
        self.refresh_pointer(InputTime::now());
        self.release_agent_takeover_for_hidden_host();
        self.output_update = true;
        self.placement_update = true;
        Ok(OperationOutcome::Applied)
    }

    pub(super) fn show_scratchpad_named(&mut self, name: &str) -> bool {
        if !self.has_mapped_scratchpad_windows(name) {
            return false;
        }
        let active = self.spaces.active();
        if self.spaces.kind(active) != Some(SpaceKind::Interactive) {
            return false;
        }
        let prev = self.active_scratchpad.replace(name.to_owned());
        if let Some(old_pad) = prev.as_deref().filter(|old| *old != name) {
            let old_roots: Vec<_> = self
                .scratchpad_windows
                .iter()
                .filter_map(|(id, pad)| (pad == old_pad).then(|| id.surface.clone()))
                .collect();
            for root in old_roots {
                self.dismiss_branch_popups(&root);
            }
        }
        let roots: Vec<_> = self
            .scratchpad_windows
            .iter()
            .filter_map(|(id, pad)| {
                (pad == name
                    && self
                        .windows
                        .get(&id.surface)
                        .is_some_and(|window| window.mapped))
                .then(|| id.surface.clone())
            })
            .collect();
        for root in roots {
            if self
                .windows
                .get(&root)
                .is_some_and(|window| window.space != active)
            {
                self.set_branch_space(&root, active);
            }
            self.raise_window_branch(&root);
        }
        self.workspaces.mark_dirty();
        self.refresh_window_suspensions();
        self.refresh_stacking_order();
        self.refresh_pointer(InputTime::now());
        self.output_update = true;
        self.placement_update = true;
        true
    }

    pub(super) fn hide_scratchpad(&mut self) -> bool {
        let Some(prev) = self.active_scratchpad.take() else {
            return false;
        };
        let roots: Vec<_> = self
            .scratchpad_windows
            .iter()
            .filter_map(|(id, pad)| (pad == &prev).then(|| id.surface.clone()))
            .collect();
        let focused_in_pad = self.focused_window().is_some_and(|focused| {
            roots
                .iter()
                .any(|root| window_in_branch(&self.windows, focused, root))
        });
        for root in &roots {
            self.dismiss_branch_popups(root);
        }
        if focused_in_pad {
            let replacement = self.fallback_active_space_focus();
            self.focus_keyboard_target(replacement);
        }
        self.workspaces.mark_dirty();
        self.refresh_window_suspensions();
        self.refresh_stacking_order();
        self.refresh_pointer(InputTime::now());
        self.output_update = true;
        self.placement_update = true;
        true
    }

    pub(super) fn toggle_scratchpad(&mut self, name: &str) -> bool {
        if self.session_lock.active()
            || self.input_activity != super::InputActivity::Enabled
            || self.interaction.is_some()
            || self.pointer.is_grabbed()
            || self.touch_grabbed()
            || name.is_empty()
            || self.spaces.kind(self.spaces.active()) != Some(SpaceKind::Interactive)
        {
            return false;
        }
        if self.active_scratchpad.as_deref() == Some(name) {
            return self.hide_scratchpad();
        }
        if !self.show_scratchpad_named(name) {
            return false;
        }
        let target = self
            .stacking
            .iter()
            .rev()
            .filter_map(|id| self.windows.get(&id.surface))
            .find(|window| {
                self.window_scratchpad_name(window) == Some(name) && self.keyboard_eligible(window)
            })
            .map(|window| window.id.clone());
        if let Some(target) = target {
            self.focus_keyboard_target(Some(target));
        }
        true
    }

    fn fallback_active_space_focus(&self) -> Option<WindowId> {
        let active = self.spaces.active();
        self.stacking
            .iter()
            .rev()
            .filter_map(|id| self.windows.get(&id.surface))
            .find(|window| {
                window.space == active
                    && !self.window_follows_interactive_space(window)
                    && self.keyboard_eligible(window)
            })
            .or_else(|| {
                self.stacking
                    .iter()
                    .rev()
                    .filter_map(|id| self.windows.get(&id.surface))
                    .find(|window| window.space == active && self.keyboard_eligible(window))
            })
            .map(|window| window.id.clone())
    }

    pub(super) fn window_in_active_space(&self, window: &Window) -> bool {
        window.space == self.spaces.active() && !self.window_scratchpad_hidden(window)
    }

    pub(super) fn window_space_visible(&self, window: &Window, _output: Option<&WeakOutput>) -> bool {
        window.space == self.spaces.active() && !self.window_scratchpad_hidden(window)
    }

    pub(super) fn window_space_rendered(&self, window: &Window) -> bool {
        (window.space == self.spaces.active() || self.spaces.is_agent(window.space))
            && !self.window_scratchpad_hidden(window)
    }

    pub(super) fn set_branch_space(&mut self, root: &super::ObjectId, target: SpaceId) {
        let surfaces: Vec<_> = self
            .windows
            .values()
            .filter(|window| window_in_branch(&self.windows, &window.id, root))
            .map(|window| (window.id.clone(), window.space, window.surface().clone()))
            .collect();
        let target_is_agent = self.spaces.is_agent(target);
        let agent_output = target_is_agent
            .then(|| self.agent_spaces.output(target))
            .flatten();
        let desktop_output = (!target_is_agent)
            .then(|| self.outputs.focused().map(|output| output.output.clone()))
            .flatten();
        for (id, old_space, surface) in surfaces {
            if old_space != target && self.spaces.is_agent(old_space) {
                self.retire_agent_window(old_space, &id, &surface);
            }
            if let Some(window) = self.windows.get_mut(&id.surface) {
                if window.space != target {
                    self.workspaces.mark_dirty();
                }
                window.space = target;
                window.motion = None;
                if window.mapped {
                    if target_is_agent {
                        window.output = agent_output.clone();
                    } else if self.spaces.is_agent(old_space) || window.output.is_none() {
                        window.output = desktop_output.clone();
                    }
                }
            }
            if let Some(out) = agent_output.as_ref().filter(|_| target_is_agent) {
                out.enter(&surface);
            }
        }
        if !target_is_agent
            && let Some(surface) = self.surfaces.get(root).cloned()
        {
            self.refresh_output_tree(&surface);
        }
    }

    fn slide_space_windows_out(
        &mut self,
        space: SpaceId,
        branch_root: Option<&ObjectId>,
        shift_sign: f64,
    ) {
        let outgoing_windows: Vec<_> = self
            .scene_windows(None)
            .filter(|window| {
                branch_root.is_none_or(|root| window_in_branch(&self.windows, &window.id, root))
                    && window.space == space
                    && !self.window_follows_interactive_space(window)
                    && !self.window_scratchpad_hidden(window)
                    && window.mapped
                    && !window.is_minimized()
                    && window.location.is_some()
                    && !self.tab_hidden(window)
                    && !window
                        .x11()
                        .is_some_and(|surface| surface.is_override_redirect())
            })
            .map(|window| {
                let output_w = self
                    .window_output(window)
                    .map_or(1280., |output| output.configuration.bounds().size.w);
                (window.id.surface.clone(), output_w)
            })
            .collect();
        for (surface, output_w) in outgoing_windows {
            let shift_x = shift_sign * (output_w * 0.16).clamp(96., 240.);
            if let Some(window) = self.windows.get_mut(&surface) {
                window.motion = None;
                window.visual.focus = None;
            }
            self.start_space_slide_visual(&surface, space, (shift_x, 0.).into());
        }
    }

    fn slide_space_windows_in(
        &mut self,
        space: SpaceId,
        branch_root: Option<&ObjectId>,
        shift_sign: f64,
    ) {
        let now = std::time::Instant::now();
        let speed = self.animations.speed();
        let incoming_windows: Vec<_> = self
            .windows
            .values()
            .filter(|window| {
                branch_root.is_none_or(|root| window_in_branch(&self.windows, &window.id, root))
                    && window.space == space
                    && !self.window_follows_interactive_space(window)
                    && !self.window_scratchpad_hidden(window)
                    && window.mapped
                    && !window.is_minimized()
                    && window.location.is_some()
                    && !self.tab_hidden(window)
                    && !window
                        .x11()
                        .is_some_and(|surface| surface.is_override_redirect())
            })
            .map(|window| {
                let output_w = self
                    .window_output(window)
                    .map_or(1280., |output| output.configuration.bounds().size.w);
                (window.id.surface.clone(), output_w)
            })
            .collect();
        for (surface, output_w) in incoming_windows {
            let shift_x = shift_sign * (output_w * 0.16).clamp(96., 240.);
            if let Some(window) = self.windows.get_mut(&surface) {
                window.animate_offset((shift_x, 0.).into(), now, speed);
                window.visual.focus = None;
                if window.visual.opening.is_none() {
                    window.visual.opening = Some(super::transition::Opening::space_enter());
                }
            }
        }
    }

    pub(super) fn switch_space(&mut self, target: SpaceId) -> bool {
        let blocked_by_grab = (self.pointer.is_grabbed() && !self.pointer_drag_active())
            || (self.touch_grabbed() && self.touch_drag_slot().is_none());
        let drag_to_non_interactive = self.data_device.drag.is_some()
            && self.spaces.kind(target) != Some(SpaceKind::Interactive);
        if self.session_lock.active()
            || self.input_activity != super::InputActivity::Enabled
            || !self.spaces.contains(target)
            || target == self.spaces.active()
            || self.interaction.is_some()
            || blocked_by_grab
            || drag_to_non_interactive
        {
            return false;
        }
        let outgoing = self.spaces.active();
        let animate_switch = self.animate_placements()
            && self.spaces.kind(outgoing) == Some(SpaceKind::Interactive)
            && self.spaces.kind(target) == Some(SpaceKind::Interactive);
        let direction = if self.spaces.order_key(target) >= self.spaces.order_key(outgoing) {
            1.0
        } else {
            -1.0
        };
        self.closing
            .retain(|closing| closing.space_slide_source() != Some(target));
        if animate_switch {
            self.slide_space_windows_out(outgoing, None, -direction);
        }
        let outgoing_focus = self
            .focused_window()
            .and_then(|id| self.windows.get(&id.surface))
            .filter(|window| {
                window.space == outgoing && !self.window_follows_interactive_space(window)
            })
            .and_then(Window::mapping);
        if let Some(space) = self.spaces.get_mut(outgoing)
            && outgoing_focus.is_some()
        {
            space.last_focus = outgoing_focus;
        }
        self.spaces.active = target;
        self.spaces.bump();
        self.workspaces.mark_dirty();
        if self.spaces.kind(target) == Some(SpaceKind::Interactive) {
            let following_roots: Vec<_> = self
                .windows
                .values()
                .filter(|window| {
                    window.mapped
                        && window.parent.is_none()
                        && window.space != target
                        && self.window_follows_interactive_space(window)
                })
                .map(|window| window.id.surface.clone())
                .collect();
            for root in following_roots {
                self.set_branch_space(&root, target);
            }
        }
        if animate_switch {
            self.slide_space_windows_in(target, None, direction);
        }
        if self.agent_spaces.view.as_ref().is_some_and(|view| {
            matches!(
                view.mode,
                super::AgentViewMode::Observe | super::AgentViewMode::Takeover
            )
        }) {
            self.release_agent_takeover_buttons(InputTime::now());
            self.agent_spaces.clear_view();
        }

        let saved = self
            .spaces
            .get(target)
            .and_then(|space| space.last_focus.clone());
        let next_focus = saved
            .as_ref()
            .and_then(|mapping| {
                self.windows
                    .get(&mapping.id().surface)
                    .filter(|window| {
                        window.space == target
                            && window.matches_mapping(mapping)
                            && self.keyboard_eligible(window)
                    })
                    .map(|window| window.id.clone())
            })
            .or_else(|| {
                self.stacking
                    .iter()
                    .rev()
                    .filter_map(|id| self.windows.get(&id.surface))
                    .find(|window| {
                        window.space == target
                            && !self.window_follows_interactive_space(window)
                            && self.keyboard_eligible(window)
                    })
                    .map(|window| window.id.clone())
            })
            .or_else(|| {
                self.stacking
                    .iter()
                    .rev()
                    .filter_map(|id| self.windows.get(&id.surface))
                    .find(|window| window.space == target && self.keyboard_eligible(window))
                    .map(|window| window.id.clone())
            });

        self.focus_keyboard_target(next_focus);
        self.refresh_window_suspensions();
        self.sync_x11_stacking();
        self.refresh_pointer(InputTime::now());
        if self.touch_drag_slot().is_some() {
            self.refresh_drag();
        }
        self.output_update = true;
        self.placement_update = true;
        true
    }

    pub(super) fn move_window_to_space(&mut self, id: &WindowId, target: SpaceId) -> bool {
        if self.session_lock.active()
            || self.input_activity != super::InputActivity::Enabled
            || !self.spaces.contains(target)
        {
            return false;
        }
        let Some(window) = self.window(id).filter(|window| window.mapped) else {
            return false;
        };
        let root = self.window_branch_root(window).id.clone();
        if self.windows[&root.surface].space == target {
            return false;
        }
        if self
            .interaction
            .as_ref()
            .is_some_and(|interaction| window_in_branch(&self.windows, &interaction.window, &root.surface))
        {
            return false;
        }

        let moved_focus_mapping = self.focused_window().and_then(|focused| {
            window_in_branch(&self.windows, focused, &root.surface)
                .then(|| self.windows[&focused.surface].mapping())
                .flatten()
        });
        let moved_focus_surface = self
            .focused_window()
            .filter(|focused| window_in_branch(&self.windows, focused, &root.surface))
            .cloned();

        let old_space = self.windows[&root.surface].space;
        let _ = self.cleanup_sticky_and_scratchpad(&root);
        let active = self.spaces.active();
        let animate_move = self.animate_placements()
            && self.spaces.kind(old_space) == Some(SpaceKind::Interactive)
            && self.spaces.kind(target) == Some(SpaceKind::Interactive);
        let direction = if self.spaces.order_key(target) >= self.spaces.order_key(old_space) {
            1.0
        } else {
            -1.0
        };
        if animate_move && old_space == active {
            self.slide_space_windows_out(old_space, Some(&root.surface), direction);
        }

        self.set_branch_space(&root.surface, target);

        if animate_move && target == active {
            self.slide_space_windows_in(target, Some(&root.surface), -direction);
        }

        if let Some(mapping) = moved_focus_mapping
            && let Some(space) = self.spaces.get_mut(target)
        {
            space.last_focus = Some(mapping);
        }

        if moved_focus_surface.is_some() && target != self.spaces.active() {
            let active = self.spaces.active();
            let replacement = self
                .stacking
                .iter()
                .rev()
                .filter_map(|id| self.windows.get(&id.surface))
                .find(|window| window.space == active && self.keyboard_eligible(window))
                .map(|window| window.id.clone());
            self.focus_keyboard_target(replacement);
        }

        self.refresh_window_suspensions();
        self.sync_x11_stacking();
        self.refresh_pointer(InputTime::now());
        self.release_agent_takeover_for_hidden_host();
        self.output_update = true;
        self.placement_update = true;
        true
    }
}
