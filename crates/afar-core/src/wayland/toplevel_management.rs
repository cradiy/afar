use std::collections::HashSet;

use smithay::{
    backend::renderer::utils::with_renderer_surface_state,
    input::Seat,
    output::Output,
    reexports::{
        wayland_protocols_wlr::foreign_toplevel::v1::server::{
            zwlr_foreign_toplevel_handle_v1 as handle, zwlr_foreign_toplevel_manager_v1 as manager,
        },
        wayland_server::{
            Client, DataInit, DisplayHandle, New, backend::ClientId, protocol::wl_output::WlOutput,
        },
    },
    utils::{Logical, Rectangle},
    wayland::{Dispatch2, GlobalDispatch2},
};

use super::{
    ClientState, InputActivity, ObjectId, Resource, State, Window, WindowId, WindowMode,
    WindowModeAction,
};

pub(super) struct Management {
    display: DisplayHandle,
    managers: Vec<manager::ZwlrForeignToplevelManagerV1>,
    pending_updates: Option<HashSet<ObjectId>>,
}

pub(super) struct Manager;

pub(super) struct Target {
    window: WindowId,
    mapping: u64,
}

#[derive(Debug, Clone, PartialEq)]
struct Snapshot {
    title: String,
    app_id: String,
    mode: WindowMode,
    activated: bool,
    minimized: bool,
    parent: Option<WindowId>,
    output: Option<Output>,
}

#[derive(Debug)]
struct Instance {
    manager: ObjectId,
    handle: handle::ZwlrForeignToplevelHandleV1,
    outputs: Vec<WlOutput>,
    parent: Option<ObjectId>,
}

/// Protocol observations for one mapping, never an independent window model.
#[derive(Debug)]
pub(super) struct Managed {
    snapshot: Snapshot,
    instances: Vec<Instance>,
    rectangle: Option<TaskRectangle>,
}

#[derive(Debug)]
struct TaskRectangle {
    handle: ObjectId,
    surface: ObjectId,
    area: Rectangle<f64, Logical>,
}

impl Management {
    pub fn new(display: &DisplayHandle) -> Self {
        display.create_global::<State, manager::ZwlrForeignToplevelManagerV1, _>(3, Manager);
        Self {
            display: display.clone(),
            managers: Vec::new(),
            pending_updates: None,
        }
    }
}

fn states(snapshot: &Snapshot, version: u32) -> Vec<u8> {
    [
        (
            snapshot.mode == WindowMode::Maximized,
            handle::State::Maximized,
        ),
        (snapshot.activated, handle::State::Activated),
        (snapshot.minimized, handle::State::Minimized),
        (
            snapshot.mode == WindowMode::Fullscreen && version >= 2,
            handle::State::Fullscreen,
        ),
    ]
    .into_iter()
    .filter(|(enabled, _)| *enabled)
    .flat_map(|(_, state)| (state as u32).to_ne_bytes())
    .collect()
}

fn outputs(snapshot: &Snapshot, client: &Client) -> Vec<WlOutput> {
    snapshot
        .output
        .as_ref()
        .map_or_else(Vec::new, |output| output.client_outputs(client).collect())
}

impl State {
    fn management_parent(
        &self,
        parent: &Option<WindowId>,
        manager: &ObjectId,
    ) -> Option<handle::ZwlrForeignToplevelHandleV1> {
        self.window(parent.as_ref()?)?
            .management
            .as_ref()?
            .instances
            .iter()
            .find(|instance| &instance.manager == manager)
            .map(|instance| instance.handle.clone())
    }

    fn announce_managed_toplevel(
        &mut self,
        surface: &ObjectId,
        manager: &manager::ZwlrForeignToplevelManagerV1,
    ) {
        let Some(client) = manager.client() else {
            return;
        };
        let window = &self.windows[surface];
        let snapshot = window.management.as_ref().unwrap().snapshot.clone();
        let target = Target {
            window: window.id.clone(),
            mapping: window.mapping_order,
        };
        // A disconnected subscriber can disappear between lifecycle callbacks.
        let Ok(handle) = client.create_resource::<handle::ZwlrForeignToplevelHandleV1, _, State>(
            &self.management.display,
            manager.version(),
            target,
        ) else {
            return;
        };
        manager.toplevel(&handle);
        handle.title(snapshot.title.clone());
        handle.app_id(snapshot.app_id.clone());
        handle.state(states(&snapshot, handle.version()));
        let outputs = outputs(&snapshot, &client);
        for output in &outputs {
            handle.output_enter(output);
        }
        let parent = self.management_parent(&snapshot.parent, &manager.id());
        if handle.version() >= 3 {
            handle.parent(parent.as_ref());
        }
        handle.done();
        self.windows
            .get_mut(surface)
            .unwrap()
            .management
            .as_mut()
            .unwrap()
            .instances
            .push(Instance {
                manager: manager.id(),
                handle,
                outputs,
                parent: parent.map(|parent| parent.id()),
            });
    }

    pub(super) fn retire_managed_toplevel(&mut self, surface: &ObjectId) {
        if let Some(managed) = self
            .windows
            .get_mut(surface)
            .and_then(|window| window.management.take())
        {
            for instance in managed.instances {
                instance.handle.closed();
            }
        }
    }

    fn managed_snapshot(&self, window: &Window) -> Snapshot {
        let minimized = window.is_minimized();
        Snapshot {
            title: window.title().unwrap_or_default().replace('\0', "\u{fffd}"),
            app_id: window
                .app_id()
                .unwrap_or_default()
                .replace('\0', "\u{fffd}"),
            mode: window.mode(),
            activated: self.focused_window() == Some(&window.id),
            minimized,
            parent: window.parent.clone(),
            output: if minimized {
                None
            } else {
                self.toplevel_output(&window.id.surface)
            },
        }
    }

    pub(super) fn refresh_managed_mapping(&mut self, surface: &ObjectId) {
        let Some(window) = self.windows.get(surface) else {
            return;
        };
        if !window.mapped {
            self.retire_managed_toplevel(surface);
            return;
        }
        if window.management.is_none() {
            let snapshot = self.managed_snapshot(window);
            self.windows.get_mut(surface).unwrap().management = Some(Managed {
                snapshot,
                instances: Vec::new(),
                rectangle: None,
            });
            for manager in self.management.managers.clone() {
                self.announce_managed_toplevel(surface, &manager);
            }
            // X11 association can map a parent after its child was announced.
            let children: Vec<_> = self
                .windows
                .values()
                .filter(|window| {
                    window
                        .parent
                        .as_ref()
                        .is_some_and(|parent| &parent.surface == surface)
                })
                .map(|window| window.id.surface.clone())
                .collect();
            for child in children {
                self.refresh_managed_toplevel(&child);
            }
            return;
        }
        self.refresh_managed_toplevel(surface);
    }

    pub(super) fn minimize_destination(
        &self,
        target: &ObjectId,
    ) -> Option<Rectangle<f64, Logical>> {
        let window = self.windows.get(target)?;
        if let Some(shell_rect) = self.shell_window_destination(window) {
            return Some(shell_rect);
        }
        let output = self.window_output(window)?;
        let hint = window.management.as_ref()?.rectangle.as_ref()?;
        let surface = self.surfaces.get(&hint.surface)?;
        let owner = self.surface_owner(surface)?;
        if self.scene_owner_output(&owner)?.output != output.output {
            return None;
        }
        let transform = self.surface_transform(surface)?;
        let size = with_renderer_surface_state(surface, |state| {
            state.view().map(|view| view.dst.to_f64())
        })??;
        let area = hint.area.intersection(Rectangle::from_size(size))?;
        Rectangle::new(
            transform.global(area.loc),
            area.size.upscale(transform.scale),
        )
        .intersection(output.configuration.bounds())
    }

    pub(super) fn batch_managed_toplevel_updates(
        &mut self,
        operation: impl FnOnce(&mut Self) -> bool,
    ) -> bool {
        self.management.pending_updates = Some(HashSet::new());
        let changed = operation(self);
        let mut updates = self.management.pending_updates.take().unwrap();
        let focused = self
            .focused_window()
            .map(|window| window.surface.clone())
            .filter(|surface| updates.remove(surface));
        // Publish the previous window's deactivation before the new focus.
        for surface in updates.into_iter().chain(focused) {
            self.publish_managed_toplevel(&surface);
        }
        changed
    }

    pub(super) fn refresh_managed_toplevel(&mut self, surface: &ObjectId) {
        self.observe_surface(surface, super::WindowChange::Full);
        if let Some(pending) = &mut self.management.pending_updates {
            pending.insert(surface.clone());
        } else {
            self.publish_managed_toplevel(surface);
        }
    }

    fn publish_managed_toplevel(&mut self, surface: &ObjectId) {
        let Some(window) = self
            .windows
            .get(surface)
            .filter(|window| window.mapped && window.management.is_some())
        else {
            return;
        };
        let snapshot = self.managed_snapshot(window);
        let mut managed = self
            .windows
            .get_mut(surface)
            .unwrap()
            .management
            .take()
            .unwrap();
        for instance in &mut managed.instances {
            let handle = &instance.handle;
            let Some(client) = handle.client() else {
                continue;
            };
            let mut changed = false;
            if snapshot.title != managed.snapshot.title {
                handle.title(snapshot.title.clone());
                changed = true;
            }
            if snapshot.app_id != managed.snapshot.app_id {
                handle.app_id(snapshot.app_id.clone());
                changed = true;
            }
            if snapshot.mode != managed.snapshot.mode
                || snapshot.activated != managed.snapshot.activated
                || snapshot.minimized != managed.snapshot.minimized
            {
                handle.state(states(&snapshot, handle.version()));
                changed = true;
            }
            let parent = self.management_parent(&snapshot.parent, &instance.manager);
            // Destroying a parent handle alone must not emit a parent event.
            // A newly available parent still has to resolve an earlier null.
            if handle.version() >= 3
                && (snapshot.parent != managed.snapshot.parent
                    || (instance.parent.is_none() && parent.is_some()))
            {
                handle.parent(parent.as_ref());
                instance.parent = parent.map(|parent| parent.id());
                changed = true;
            }
            let outputs = outputs(&snapshot, &client);
            for output in &instance.outputs {
                if output.is_alive() && !outputs.contains(output) {
                    handle.output_leave(output);
                    changed = true;
                }
            }
            for output in &outputs {
                if !instance.outputs.contains(output) {
                    handle.output_enter(output);
                    changed = true;
                }
            }
            instance.outputs = outputs;
            if changed {
                handle.done();
            }
        }
        managed.snapshot = snapshot;
        self.windows.get_mut(surface).unwrap().management = Some(managed);
    }

    pub(super) fn refresh_managed_outputs(&mut self) {
        let ids: Vec<_> = self.windows.keys().cloned().collect();
        for id in ids {
            self.refresh_managed_toplevel(&id);
        }
    }
}

impl GlobalDispatch2<manager::ZwlrForeignToplevelManagerV1, State> for Manager {
    fn can_view(&self, client: &Client) -> bool {
        ClientState::is_unrestricted(client)
    }

    fn bind(
        &self,
        state: &mut State,
        _: &DisplayHandle,
        _: &Client,
        resource: New<manager::ZwlrForeignToplevelManagerV1>,
        data: &mut DataInit<'_, State>,
    ) {
        let manager = data.init(resource, Manager);
        let mut windows: Vec<_> = state
            .windows
            .values()
            .filter(|window| window.mapped)
            .map(|window| {
                let mut depth = 0;
                let mut parent = window.parent.as_ref();
                while let Some(id) = parent {
                    depth += 1;
                    parent = state.windows[&id.surface].parent.as_ref();
                }
                (depth, window.mapping_order, window.id.surface.clone())
            })
            .collect();
        windows.sort_unstable_by_key(|(depth, order, _)| (*depth, *order));
        for (_, _, surface) in windows {
            state.announce_managed_toplevel(&surface, &manager);
        }
        state.management.managers.push(manager);
    }
}

impl Dispatch2<manager::ZwlrForeignToplevelManagerV1, State> for Manager {
    fn request(
        &self,
        state: &mut State,
        _: &Client,
        resource: &manager::ZwlrForeignToplevelManagerV1,
        request: manager::Request,
        _: &DisplayHandle,
        _: &mut DataInit<'_, State>,
    ) {
        match request {
            manager::Request::Stop => {
                state
                    .management
                    .managers
                    .retain(|manager| manager != resource);
                // Finished destroys the manager; its handles remain independent.
                resource.finished();
            }
            _ => unreachable!(),
        }
    }

    fn destroyed(
        &self,
        state: &mut State,
        _: ClientId,
        resource: &manager::ZwlrForeignToplevelManagerV1,
    ) {
        state
            .management
            .managers
            .retain(|manager| manager != resource);
    }
}

impl Dispatch2<handle::ZwlrForeignToplevelHandleV1, State> for Target {
    fn request(
        &self,
        state: &mut State,
        client: &Client,
        resource: &handle::ZwlrForeignToplevelHandleV1,
        request: handle::Request,
        _: &DisplayHandle,
        _: &mut DataInit<'_, State>,
    ) {
        let Some(window) = state
            .window(&self.window)
            .filter(|window| window.mapped && window.mapping_order == self.mapping)
        else {
            return;
        };
        if let handle::Request::SetRectangle {
            surface,
            x,
            y,
            width,
            height,
        } = request
        {
            if width < 0 || height < 0 || surface.client().as_ref() != Some(client) {
                resource.post_error(
                    handle::Error::InvalidRectangle,
                    "invalid task rectangle dimensions or surface",
                );
                return;
            }
            let managed = state
                .windows
                .get_mut(&self.window.surface)
                .unwrap()
                .management
                .as_mut()
                .unwrap();
            if width == 0 && height == 0 {
                if managed
                    .rectangle
                    .as_ref()
                    .is_some_and(|hint| hint.handle == resource.id())
                {
                    managed.rectangle = None;
                }
            } else {
                managed.rectangle = Some(TaskRectangle {
                    handle: resource.id(),
                    surface: surface.id(),
                    area: Rectangle::new(
                        (f64::from(x), f64::from(y)).into(),
                        (f64::from(width), f64::from(height)).into(),
                    ),
                });
            }
            return;
        }
        if state.session_lock.active() || state.input_activity != InputActivity::Enabled {
            return;
        }
        let action = match request {
            handle::Request::Activate { seat } => {
                if Seat::<State>::from_resource(&seat).as_ref() == Some(&state.seat) {
                    state.activate_window(&self.window);
                }
                return;
            }
            handle::Request::Close => {
                state.close_window(&self.window);
                return;
            }
            handle::Request::SetMaximized => WindowModeAction::SetMaximized(true),
            handle::Request::UnsetMaximized => WindowModeAction::SetMaximized(false),
            handle::Request::SetFullscreen { output } => {
                if output.as_ref().is_some_and(|output| {
                    state.window_output(window).is_none_or(|current| {
                        Output::from_resource(output).as_ref() != Some(&current.output)
                    })
                }) {
                    return;
                }
                WindowModeAction::SetFullscreen(true)
            }
            handle::Request::UnsetFullscreen => WindowModeAction::SetFullscreen(false),
            handle::Request::SetMinimized => {
                state.set_window_minimized(&self.window, true);
                return;
            }
            handle::Request::UnsetMinimized => {
                state.set_window_minimized(&self.window, false);
                return;
            }
            handle::Request::Destroy => return,
            _ => unreachable!(),
        };
        state.change_window_mode(&self.window, action);
    }

    fn destroyed(
        &self,
        state: &mut State,
        _: ClientId,
        resource: &handle::ZwlrForeignToplevelHandleV1,
    ) {
        if let Some(managed) = state
            .windows
            .get_mut(&self.window.surface)
            .and_then(|window| window.management.as_mut())
        {
            managed
                .instances
                .retain(|instance| instance.handle != *resource);
            if managed
                .rectangle
                .as_ref()
                .is_some_and(|hint| hint.handle == resource.id())
            {
                managed.rectangle = None;
            }
        }
    }
}
