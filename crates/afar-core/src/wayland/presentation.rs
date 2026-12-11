use std::time::Duration;

use rustix::time::ClockId;
use smithay::{
    backend::renderer::element::{Id, RenderElementPresentationState, RenderElementStates},
    desktop::utils::SurfacePresentationFeedback,
    output::{Output, WeakOutput},
    reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind,
    wayland::{
        compositor::{TraversalAction, with_surface_tree_downward},
        presentation::{PresentationState, Refresh},
    },
};

use super::{State, WaylandServer};

/// Committed visible updates owned by one composed frame. Dropping an
/// unpresented frame discards its feedback through SurfacePresentationFeedback.
#[derive(Debug)]
#[must_use]
pub struct ScenePresentation {
    output: Output,
    callbacks: Vec<SurfacePresentationFeedback>,
    refresh: Duration,
}

impl ScenePresentation {
    /// Called only after the backend confirms that this frame was displayed.
    pub fn presented(self, clock: ClockId, time: Duration, sequence: u64, flags: Kind) {
        self.presented_with_vrr(clock, time, sequence, flags, false);
    }

    /// Report confirmed display presentation, marking variable refresh outputs
    /// with `Refresh::variable` per `wp_presentation_feedback` v2.
    pub fn presented_with_vrr(
        mut self,
        clock: ClockId,
        time: Duration,
        sequence: u64,
        flags: Kind,
        variable_refresh: bool,
    ) {
        let refresh = if variable_refresh {
            Refresh::variable(self.refresh)
        } else {
            Refresh::fixed(self.refresh)
        };
        for mut feedback in self.callbacks.drain(..) {
            feedback.presented(&self.output, clock as u32, time, refresh, sequence, flags);
        }
    }
}

impl WaylandServer {
    /// Publish standard wp_presentation v2 when the backend can report actual
    /// display completion. The clock remains fixed for this server's lifetime.
    pub fn enable_presentation(&mut self, clock: ClockId) {
        assert!(
            self.state.presentation.is_none(),
            "presentation clock is fixed"
        );
        self.state.presentation = Some(PresentationState::new::<State>(
            &self.display.handle(),
            clock as u32,
        ));
        self.state.fifo.enable(&self.display.handle());
        if clock == ClockId::Monotonic {
            self.state.commit_timing.enable(&self.display.handle());
        }
    }

    /// Take feedback after successful composition, before dispatching another
    /// client commit. Hidden, occluded, pending and synchronized cached updates
    /// remain surface-owned until eligible or superseded.
    pub fn capture_scene_presentation(
        &self,
        identity: &WeakOutput,
        visibility: &RenderElementStates,
    ) -> Option<ScenePresentation> {
        self.state.presentation.as_ref()?;
        let output = self.state.outputs.get(identity)?;
        let mut callbacks = Vec::new();
        self.for_each_scene_root(Some(identity), |root| {
            with_surface_tree_downward(
                root,
                (),
                |_, _, _| TraversalAction::DoChildren(()),
                |surface, states, _| {
                    let surface_id = Id::from_wayland_resource(surface);
                    if let Some(render_state) = visibility.element_render_state(surface_id)
                        && render_state.presentation_state
                            != RenderElementPresentationState::Skipped
                    {
                        let per_surface_flags = if render_state.presentation_state
                            == RenderElementPresentationState::ZeroCopy
                        {
                            Kind::ZeroCopy
                        } else {
                            Kind::empty()
                        };
                        if let Some(feedback) =
                            SurfacePresentationFeedback::from_states(states, per_surface_flags)
                        {
                            callbacks.push(feedback);
                        }
                    }
                },
                |_, _, _| true,
            );
        });
        if callbacks.is_empty() {
            return None;
        }
        let rate = output.configuration.refresh_millihertz;
        Some(ScenePresentation {
            output: output.output.clone(),
            callbacks,
            refresh: if rate > 0 {
                Duration::from_nanos(1_000_000_000_000 / rate as u64)
            } else {
                Duration::ZERO
            },
        })
    }
}
