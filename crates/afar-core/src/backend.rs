use std::fmt;

use smithay::{
    backend::{
        SwapBuffersError,
        renderer::{
            Color32F,
            damage::{Error as DamageError, RenderOutputResult},
            element::{RenderElement, RenderElementStates},
            gles::{GlesError, GlesRenderer},
            sync::SyncPoint,
        },
        winit::{self, WinitEventLoop, WinitGraphicsBackend},
    },
    reexports::winit::window::{Window, WindowAttributes},
    utils::Transform,
};

use crate::composition::{OutputCompositor, OutputGeometry};

mod capture;
mod completion;
mod device;
mod devices;
mod direct;
mod direct_device;
mod discovery;
mod gamma;
mod gbm;
mod gpu;
mod kms;
mod scheduling;
mod seat;
mod seat_input;

pub use capture::{CursorCapture, CursorScene, OutputCapture};
pub use completion::{FrameCompletion, UnexportableFrame};
pub use device::{DeviceAllocator, DeviceRenderer, DeviceRendererError};
pub use devices::{DrmDeviceEvent, DrmDeviceOpenError, DrmDeviceProbes, DrmDeviceSource};
pub use direct::{
    CursorElements, DirectFrame, DirectFrameError, DirectOutput, DirectOutputError, DirectProgress,
};
pub use direct_device::{DirectDevice, DirectDeviceError, DirectDeviceSource};
pub use discovery::{
    CrtcAssignment, CrtcPlan, CrtcPlanError, CrtcUnavailable, CrtcUnavailableReason, DrmConnector,
    DrmConnectorChange, DrmOutputError, DrmOutputEvent, DrmOutputSnapshot, DrmOutputSource,
    DrmProbe, DrmProbeKind,
};
pub use gamma::GammaDevice;
pub use gbm::{GbmFrame, GbmOutput, GbmOutputError, GbmRendered};
pub use gpu::{
    GpuDeviceInfo, GpuKind, GpuMode, GpuRenderSelection, PRIME_OFFLOAD_ENV_KEYS,
    discover_gpu_devices, prime_offload_env, select_render_device,
};
pub use kms::{
    HardwareCursorBitmap, KmsDevice, KmsError, KmsEvent, KmsFramebuffer, KmsOutputId,
    KmsOutputInfo, KmsSource, KmsSubmitError, open_non_master_drm_fd,
};
pub use scheduling::OutputSchedule;
pub use seat::{SeatError, SeatSession, SeatSource};
pub use seat_input::{
    AccelSpeed, AccelerationProfile, ClickMethod, DeviceParameters, InputConfiguration,
    ScrollFactor, SeatInputError, SeatInputEvent, SeatInputOpenError, SeatInputSource,
    SeatInputState,
};
pub(crate) use seat_input::is_touchpad_device;

/// One Wayland-hosted output. Host events remain on the compositor's event loop;
/// this object owns only its graphics target and per-output composition history.
pub struct NestedOutput {
    graphics: WinitGraphicsBackend<GlesRenderer>,
    composition: OutputCompositor,
    rendered_geometry: OutputGeometry,
    scale_override: Option<f64>,
}

/// A submitted frame is not proof of host presentation. The caller keeps its
/// scene elements alive until `sync` signals, and paces callbacks from host events.
pub struct NestedFrame {
    pub submitted: bool,
    pub sync: SyncPoint,
    pub states: RenderElementStates,
}

#[derive(Debug)]
pub enum NestedRenderError {
    Bind(SwapBuffersError),
    Render(DamageError<GlesError>),
    /// Rendering has finished queuing GPU work even if the host rejects submission.
    /// Retain scene elements until this sync point signals before releasing them.
    Submit {
        error: SwapBuffersError,
        sync: SyncPoint,
    },
}

impl fmt::Display for NestedRenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bind(error) => write!(f, "failed to bind nested output: {error}"),
            Self::Render(error) => write!(f, "failed to render nested output: {error}"),
            Self::Submit { error, .. } => write!(f, "failed to submit nested output: {error}"),
        }
    }
}

impl std::error::Error for NestedRenderError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(match self {
            Self::Bind(error) | Self::Submit { error, .. } => error,
            Self::Render(error) => error,
        })
    }
}

impl NestedRenderError {
    /// A failed draw or submission can still have queued GPU work. Use this
    /// point to retire its scene through FrameCompletion. If no point exists,
    /// quiesce the backend before releasing scene resources.
    pub fn completion_sync(&self) -> Option<&SyncPoint> {
        match self {
            Self::Render(DamageError::RenderingAborted { sync, .. })
            | Self::Submit { sync, .. } => Some(sync),
            _ => None,
        }
    }
}

impl NestedOutput {
    /// Nested capture completes at GPU copy completion, independently of host presentation.
    pub fn enable_screencopy(
        &mut self,
        server: &mut crate::wayland::WaylandServer,
    ) -> std::io::Result<()> {
        capture::probe(self.renderer())?;
        server.enable_screencopy();
        capture::enable_dma(self.renderer(), server);
        Ok(())
    }

    pub fn new(attributes: WindowAttributes) -> Result<(Self, WinitEventLoop), winit::Error> {
        let (graphics, events) = winit::init_from_attributes::<GlesRenderer>(attributes)?;
        let geometry = output_geometry(&graphics);
        Ok((
            Self {
                graphics,
                composition: OutputCompositor::new(geometry),
                rendered_geometry: geometry,
                scale_override: None,
            },
            events,
        ))
    }

    /// Derives sampling feedback from this renderer's EGL device and import formats.
    pub fn dmabuf_capabilities(&mut self) -> std::io::Result<crate::wayland::DmabufCapabilities> {
        device::dmabuf_capabilities(self.renderer())
    }

    pub fn renderer(&mut self) -> &mut GlesRenderer {
        self.graphics.renderer()
    }

    /// Opens the renderer's render node, without taking a KMS master lease.
    pub fn explicit_sync_capabilities(
        &mut self,
    ) -> std::io::Result<crate::wayland::ExplicitSyncCapabilities> {
        device::explicit_sync_capabilities(self.renderer())
    }

    pub fn window(&self) -> &dyn Window {
        self.graphics.window()
    }

    /// Current physical target with the compositor's selected logical scale.
    pub fn geometry(&self) -> OutputGeometry {
        let mut geometry = output_geometry(&self.graphics);
        if let Some(scale) = self.scale_override {
            geometry.scale = scale.into();
        }
        geometry
    }

    /// Host density is the default when the owner has no explicit scale.
    pub fn host_scale(&self) -> f64 {
        self.graphics.scale_factor()
    }

    /// The owner validates scale before changing client-visible output state.
    /// Composition history is replaced on the next admitted frame, preserving
    /// any scene still retained by an outstanding GPU completion.
    pub fn set_scale(&mut self, scale: Option<f64>) {
        assert!(scale.is_none_or(|scale| scale.is_finite() && scale > 0.));
        self.scale_override = scale;
    }

    /// Requires a full repaint after target contents are discarded.
    pub fn invalidate(&mut self) {
        self.composition.invalidate();
    }

    /// Requests a redraw paced by the host's next frame callback without
    /// swapping buffers. Use after an unchanged composition that still needs
    /// to pace client callbacks; idle outputs need no such request.
    pub fn request_paced_redraw(&self) {
        let window = self.window();
        window.pre_present_notify();
        window
            .cast_ref::<smithay::reexports::winit::platform::wayland::Window>()
            .expect("nested output uses the Wayland backend")
            .surface()
            .commit();
        window.request_redraw();
    }

    /// Applies host size and close notifications to output admission. The owner
    /// still handles input and redraw events and retains completion sources.
    /// A resized output cannot bypass an in-flight frame; zero size suspends
    /// rendering, and restoring it requires a repaint even at the old size.
    pub fn handle_event(&mut self, event: &winit::WinitEvent, schedule: &mut OutputSchedule) {
        let wake = match event {
            winit::WinitEvent::Resized { size, .. } if size.w <= 0 || size.h <= 0 => {
                self.invalidate();
                schedule.suspend();
                false
            }
            winit::WinitEvent::Resized { size, scale_factor } => {
                let resumed = schedule.resume();
                let geometry = OutputGeometry {
                    size: *size,
                    scale: self.scale_override.unwrap_or(*scale_factor).into(),
                    ..self.rendered_geometry
                };
                if geometry != self.rendered_geometry {
                    schedule.request_update() || resumed
                } else {
                    resumed
                }
            }
            winit::WinitEvent::CloseRequested => {
                schedule.close();
                false
            }
            _ => false,
        };
        if wake {
            self.window().request_redraw();
        }
    }

    /// Composes and submits only damaged frames. A zero-sized host target is
    /// suspended (`None`); it must not be resized or submitted to EGL.
    /// Rendering never waits for GPU completion or emits client frame callbacks.
    pub fn render<E>(
        &mut self,
        elements: &[E],
        clear_color: Color32F,
    ) -> Result<Option<NestedFrame>, NestedRenderError>
    where
        E: RenderElement<GlesRenderer>,
    {
        let geometry = self.geometry();
        if geometry.size.w == 0 || geometry.size.h == 0 {
            self.composition.invalidate();
            return Ok(None);
        }
        // The previous EGL target's age cannot describe a resized surface.
        let geometry_changed = geometry != self.rendered_geometry;
        if geometry_changed {
            self.composition.configure(geometry);
            self.rendered_geometry = geometry;
        }
        let rendered = {
            let (renderer, mut target, age) = match self.graphics.bind() {
                Ok(target) => target,
                Err(error) => {
                    self.composition.invalidate();
                    return Err(NestedRenderError::Bind(error));
                }
            };
            let age = if geometry_changed { 0 } else { age };
            match self
                .composition
                .render(renderer, &mut target, age, elements, clear_color)
            {
                Ok(rendered) => rendered,
                Err(error) => {
                    self.composition.invalidate();
                    return Err(NestedRenderError::Render(error));
                }
            }
        };
        let RenderOutputResult {
            sync,
            damage,
            states,
        } = rendered;
        let submitted = damage.is_some();
        if let Some(damage) = damage
            && let Err(error) = self.graphics.submit(Some(damage))
        {
            self.composition.invalidate();
            return Err(NestedRenderError::Submit { error, sync });
        }
        Ok(Some(NestedFrame {
            submitted,
            sync,
            states,
        }))
    }
}

fn output_geometry(graphics: &WinitGraphicsBackend<GlesRenderer>) -> OutputGeometry {
    OutputGeometry {
        size: graphics.window_size(),
        scale: graphics.scale_factor().into(),
        // EGL's window framebuffer has the opposite vertical origin.
        transform: Transform::Flipped180,
    }
}
