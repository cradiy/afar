use smithay::{
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge,
    utils::{Logical, Point, Rectangle, Serial},
};

use super::super::{State, WaylandServer, WindowId, WindowMapping};

/// One authenticated tile resize. The core owns its input lifetime; the built-in
/// layout owns the affected dividers and proposes a constraint-checked batch.
#[derive(Debug, Clone)]
pub struct WindowLayoutResize {
    pub target: WindowMapping,
    pub serial: Serial,
    pub initial: Rectangle<i32, Logical>,
    pub edges: ResizeEdge,
    pub delta: Point<f64, Logical>,
    pub finished: bool,
    pub cancelled: bool,
}

impl WindowLayoutResize {
    pub(super) fn step(
        &self,
        current: Rectangle<i32, Logical>,
        delta: Point<i32, Logical>,
    ) -> Point<f64, Logical> {
        let edge = self.edges as u32;
        let width = f64::from(current.size.w) - f64::from(self.initial.size.w);
        let height = f64::from(current.size.h) - f64::from(self.initial.size.h);
        let displacement: Point<f64, Logical> = (
            if edge & 4 != 0 {
                -width
            } else if edge & 8 != 0 {
                width
            } else {
                0.
            },
            if edge & 1 != 0 {
                -height
            } else if edge & 2 != 0 {
                height
            } else {
                0.
            },
        )
            .into();
        displacement + delta.to_f64()
    }

    pub(super) fn new(
        target: WindowMapping,
        serial: Serial,
        initial: Rectangle<i32, Logical>,
        edges: ResizeEdge,
    ) -> Self {
        Self {
            target,
            serial,
            initial,
            edges,
            delta: (0., 0.).into(),
            finished: false,
            cancelled: false,
        }
    }
}

impl WaylandServer {
    /// Completed/cancelled input is delivered once before the next live sample.
    pub fn take_window_layout_resize(&mut self) -> Option<WindowLayoutResize> {
        self.state
            .layout_resize_finished
            .take()
            .or_else(|| self.state.interaction.as_ref()?.layout_resize.clone())
    }
}

impl State {
    pub(in super::super) fn layout_resizing(&self, target: &WindowId) -> bool {
        self.interaction
            .as_ref()
            .and_then(|interaction| interaction.layout_resize.as_ref())
            .is_some_and(|resize| resize.target.id() == target)
    }

    pub(in super::super) fn owns_layout_resize(&self, proposal: &WindowLayoutResize) -> bool {
        self.interaction
            .as_ref()
            .and_then(|interaction| interaction.layout_resize.as_ref())
            .is_some_and(|resize| {
                resize.target == proposal.target
                    && resize.serial == proposal.serial
                    && self.window(resize.target.id()).is_some_and(|window| {
                        window.mapping().as_ref() == Some(&resize.target) && !window.is_minimized()
                    })
            })
    }
}
