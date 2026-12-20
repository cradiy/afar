use std::ops::ControlFlow;

use smithay::wayland::shell::wlr_layer::Layer;
use smithay::{
    backend::renderer::element::{
        Kind,
        memory::MemoryRenderBufferRenderElement,
        solid::{SolidColorBuffer, SolidColorRenderElement},
        surface::WaylandSurfaceRenderElement,
        utils::CropRenderElement,
    },
    desktop::{
        WindowSurfaceType,
        utils::{bbox_from_surface_tree, under_from_surface_tree},
    },
    utils::{Logical, Point, Rectangle, Scale},
    wayland::{compositor::with_states, shell::xdg::SurfaceCachedState},
};

use super::appearance::{
    AppearanceRenderer, RingElement, RoundedSurface, ShadowElement, ShadowSpec, Shape, SurfaceStyle,
};
use super::{ObjectId, Resource, State, WaylandServer, Window, WindowId, WlSurface};
use smithay::output::WeakOutput;

pub enum SceneElement<R: AppearanceRenderer> {
    Surface(WaylandSurfaceRenderElement<R>),
    CursorSurface(WaylandSurfaceRenderElement<R>),
    Backdrop(SolidColorRenderElement),
    Cursor(MemoryRenderBufferRenderElement<R>),
    Decoration(MemoryRenderBufferRenderElement<R>),
    CroppedDecoration(CropRenderElement<MemoryRenderBufferRenderElement<R>>),
    Rounded(RoundedSurface<R>),
    Ring(RingElement<R>),
    Shadow(ShadowElement<R>),
    Window(super::transition::WindowElement<R>),
    Blur(super::background::BlurElement<R>),
    Preview(super::switcher::PreviewElement<R>),
    Overlay(super::overlay::OverlayQuad<R>),
    Frozen(super::screenshot::FrozenFrameElement<R>),
}

macro_rules! scene_dispatch {
    ($value:expr, $element:ident => $body:expr) => {
        match $value {
            Self::Surface($element) => $body,
            Self::CursorSurface($element) => $body,
            Self::Backdrop($element) => $body,
            Self::Cursor($element) => $body,
            Self::Decoration($element) => $body,
            Self::CroppedDecoration($element) => $body,
            Self::Rounded($element) => $body,
            Self::Ring($element) => $body,
            Self::Shadow($element) => $body,
            Self::Window($element) => $body,
            Self::Blur($element) => $body,
            Self::Preview($element) => $body,
            Self::Overlay($element) => $body,
            Self::Frozen($element) => $body,
        }
    };
}

use smithay::{
    backend::renderer::{
        element::{Element, Id, RenderElement, UnderlyingStorage},
        utils::{CommitCounter, DamageSet, OpaqueRegions},
    },
    utils::{Buffer as BufferCoord, Physical, Transform, user_data::UserDataMap},
};

impl<R: AppearanceRenderer> Element for SceneElement<R> {
    fn id(&self) -> &Id {
        scene_dispatch!(self, e => e.id())
    }
    fn current_commit(&self) -> CommitCounter {
        scene_dispatch!(self, e => e.current_commit())
    }
    fn src(&self) -> Rectangle<f64, BufferCoord> {
        scene_dispatch!(self, e => e.src())
    }
    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        scene_dispatch!(self, e => e.geometry(scale))
    }
    fn transform(&self) -> Transform {
        scene_dispatch!(self, e => e.transform())
    }
    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        scene_dispatch!(self, e => e.damage_since(scale, commit))
    }
    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        scene_dispatch!(self, e => e.opaque_regions(scale))
    }
    fn alpha(&self) -> f32 {
        scene_dispatch!(self, e => e.alpha())
    }
    fn kind(&self) -> Kind {
        if matches!(self, Self::CursorSurface(_)) {
            return Kind::Cursor;
        }
        scene_dispatch!(self, e => e.kind())
    }
    fn is_framebuffer_effect(&self) -> bool {
        scene_dispatch!(self, e => e.is_framebuffer_effect())
    }
}
impl<R: AppearanceRenderer> RenderElement<R> for SceneElement<R>
where
    R::TextureId: 'static,
{
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, BufferCoord>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque: &[Rectangle<i32, Physical>],
        cache: Option<&UserDataMap>,
    ) -> Result<(), R::Error> {
        scene_dispatch!(self, e => RenderElement::<R>::draw(e, frame, src, dst, damage, opaque, cache))
    }
    fn underlying_storage(&self, renderer: &mut R) -> Option<UnderlyingStorage<'_>> {
        scene_dispatch!(self, e => RenderElement::<R>::underlying_storage(e, renderer))
    }
    fn capture_framebuffer(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, BufferCoord>,
        dst: Rectangle<i32, Physical>,
        cache: &UserDataMap,
    ) -> Result<(), R::Error> {
        scene_dispatch!(self, e => RenderElement::<R>::capture_framebuffer(e, frame, src, dst, cache))
    }
}
impl<R: AppearanceRenderer> From<SolidColorRenderElement> for SceneElement<R> {
    fn from(element: SolidColorRenderElement) -> Self {
        Self::Backdrop(element)
    }
}
impl<R: AppearanceRenderer> From<WaylandSurfaceRenderElement<R>> for SceneElement<R> {
    fn from(element: WaylandSurfaceRenderElement<R>) -> Self {
        Self::Surface(element)
    }
}
impl<R: AppearanceRenderer> From<MemoryRenderBufferRenderElement<R>> for SceneElement<R> {
    fn from(element: MemoryRenderBufferRenderElement<R>) -> Self {
        Self::Cursor(element)
    }
}

/// An input-region hit in desktop logical coordinates. The position is relative
/// to the hit wl_surface, after subtracting placement and subsurface offsets.
#[derive(Debug)]
pub struct WindowHit {
    pub window: WindowId,
    pub surface: ObjectId,
    pub position: Point<f64, Logical>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum SceneOwner {
    Window(WindowId),
    Layer(super::layer::LayerId),
}

impl SceneOwner {
    pub(super) fn surface(&self) -> &ObjectId {
        match self {
            Self::Window(id) => &id.surface,
            Self::Layer(id) => &id.surface,
        }
    }

    pub(super) fn window(&self) -> Option<&WindowId> {
        match self {
            Self::Window(id) => Some(id),
            Self::Layer(_) => None,
        }
    }
}

/// A scene hit owns its exact surface and desktop origin. Some input targets,
/// such as lock surfaces, do not belong to a managed window.
pub(super) enum SceneHit {
    Surface(SurfaceHit),
    Tab(Option<super::WindowMapping>),
    Titlebar {
        window: WindowId,
        part: super::titlebar::TitlebarPart,
    },
}

pub(super) struct SurfaceHit {
    pub surface: WlSurface,
    pub origin: Point<f64, Logical>,
    pub window: Option<WindowId>,
    pub scale: Scale<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct SurfaceTransform {
    pub origin: Point<f64, Logical>,
    pub scale: Scale<f64>,
}

impl SurfaceTransform {
    pub fn local(self, point: Point<f64, Logical>) -> Point<f64, Logical> {
        let relative = point - self.origin;
        (relative.x / self.scale.x, relative.y / self.scale.y).into()
    }
    pub fn global(self, point: Point<f64, Logical>) -> Point<f64, Logical> {
        self.origin + Point::from((point.x * self.scale.x, point.y * self.scale.y))
    }
    pub fn input_origin(self, point: Point<f64, Logical>) -> Point<f64, Logical> {
        // Smithay seats subtract an origin; rebasing it per event applies the
        // inverse scale while retaining desktop coordinates for grabs.
        point - self.local(point)
    }
}

impl SurfaceHit {
    pub fn transform(&self) -> SurfaceTransform {
        SurfaceTransform {
            origin: self.origin,
            scale: self.scale,
        }
    }
}

pub(super) enum SceneNode<'a> {
    Closing(&'a super::transition::Closing),
    ClosingLayer(&'a super::transition::ClosingLayer),
    Tabs {
        window: &'a WindowId,
        group: &'a super::tabs::Group,
        window_rect: Rectangle<f64, Logical>,
    },
    Titlebar {
        window: &'a Window,
        rect: Rectangle<f64, Logical>,
        maximized: bool,
    },
    AgentView,
    Tree {
        surface: &'a WlSurface,
        origin: Point<f64, Logical>,
        window: Option<&'a Window>,
        layer: Option<&'a super::layer::LayerId>,
        input: bool,
        decorate: bool,
        cursor: bool,
    },
    Backdrop {
        buffer: &'a SolidColorBuffer,
        area: Rectangle<f64, Logical>,
        alpha: f32,
        occludes_output: bool,
        fullscreen_boundary: bool,
        input: bool,
    },
}

impl Window {
    /// Accepted desktop position of the effective window geometry's top left.
    /// Unmapping discards placement; remapping requires a new placement decision.
    pub fn location(&self) -> Option<Point<i32, Logical>> {
        self.location
    }

    /// Position in the latest sampled scene, including compositor motion.
    /// Pointer policies use this; logical layout and control state use location.
    pub fn displayed_location(&self) -> Option<Point<f64, Logical>> {
        self.location.map(|location| {
            let target = location.to_f64() + self.motion_offset();
            let base_size = self.layout_displayed_size().unwrap();
            let rect = self.visual.opening.as_ref().map_or_else(
                || Rectangle::new(target, base_size),
                |opening| opening.geometry(Rectangle::new(target, base_size)),
            );
            let scale_delta = (1.0 + self.swap_scale_offset()).max(0.1) - 1.0;
            let arc = self.swap_arc_offset();
            Point::from((
                rect.loc.x - rect.size.w * scale_delta * 0.5 + arc.x,
                rect.loc.y - rect.size.h * scale_delta * 0.5 + arc.y,
            ))
        })
    }

    /// Computes committed client content geometry by walking the surface tree.
    pub(super) fn compute_content_geometry(&self) -> Option<Rectangle<i32, Logical>> {
        self.mapped.then(|| {
            if self.native().is_some() {
                surface_geometry(self.surface())
            } else {
                bbox_from_surface_tree(self.surface(), (0, 0))
            }
        })
    }

    /// Committed client content geometry clamped to mapped surface bounds,
    /// without any compositor-drawn titlebar chrome.
    #[inline]
    pub(super) fn content_geometry(&self) -> Option<Rectangle<i32, Logical>> {
        self.mapped
            .then_some(self.cached_content_geometry)
            .flatten()
    }

    /// Effective outer window geometry including compositor titlebar chrome.
    /// Client-committed geometry offsets (`loc`) stay unchanged; outer height
    /// includes `self.titlebar_height`.
    pub fn geometry(&self) -> Option<Rectangle<i32, Logical>> {
        self.content_geometry().map(|mut geometry| {
            geometry.size.h = geometry.size.h.saturating_add(self.titlebar_height);
            geometry
        })
    }

    pub(super) fn surface_origin(&self) -> Point<f64, Logical> {
        let scale = self.content_scale();
        self.visual_location() + Point::from((0.0, f64::from(self.titlebar_height) * scale.y))
            - self
                .content_geometry()
                .expect("scene window is mapped")
                .loc
                .to_f64()
                .upscale(scale)
    }

    pub(super) fn unwarped_surface_origin(&self) -> Point<f64, Logical> {
        let scale = self.layout_content_scale();
        let loc = self.location.expect("scene window is placed").to_f64() + self.motion_offset();
        loc + Point::from((0.0, f64::from(self.titlebar_height) * scale.y))
            - self
                .content_geometry()
                .expect("scene window is mapped")
                .loc
                .to_f64()
                .upscale(scale)
    }

    pub(super) fn unwarped_appearance_rect(&self) -> Option<Rectangle<f64, Logical>> {
        (self.mode() == super::WindowMode::Normal
            && !self
                .x11()
                .is_some_and(|surface| surface.is_override_redirect()))
        .then(|| {
            Rectangle::new(
                self.location.expect("scene window is placed").to_f64() + self.motion_offset(),
                self.layout_displayed_size().unwrap(),
            )
        })
    }
}

type ScenePrograms<R> = (
    Option<<R as AppearanceRenderer>::Programs>,
    Option<<R as AppearanceRenderer>::BlurPrograms>,
);

impl WaylandServer {
    /// Placed windows in the front-to-back activation order.
    pub fn stacked_windows(&self) -> impl DoubleEndedIterator<Item = &Window> + ExactSizeIterator {
        self.state
            .stacking
            .iter()
            .rev()
            .map(|id| &self.state.windows[&id.surface])
    }

    /// Placed windows in front-to-back scene order, including stacking priorities.
    pub fn scene_windows(&self) -> impl DoubleEndedIterator<Item = &Window> {
        self.state.scene_windows(None)
    }

    /// Accepts a placement for a mapped window. First placement inserts and
    /// raises its branch; moving an existing window preserves stacking. Returns
    /// whether the scene changed. Stale or unmapped targets are rejected. First
    /// placement admits constrained windows at their committed mode geometry;
    /// later owner movement is restricted to windows in stable floating mode.
    pub fn place_window(&mut self, id: &WindowId, location: Point<i32, Logical>) -> bool {
        if self.session_locked() {
            return false;
        }
        if !self.window(id).is_some_and(|window| window.mapped) {
            return false;
        }
        if self.window(id).unwrap().location.is_some()
            && !self.window(id).unwrap().accepts_floating_operation()
        {
            return false;
        }
        if self.window(id).unwrap().location == Some(location) {
            return false;
        }
        let inserted = self.window(id).unwrap().location.is_none();
        self.state.place_window_geometry(id, location);
        self.state
            .finish_window_placements(std::iter::once(id), inserted);
        true
    }

    /// Raises a placed window and all its placed descendants, preserving their
    /// relative order. Returns whether stacking changed; no focus is granted.
    pub fn raise_window(&mut self, id: &WindowId) -> bool {
        self.state.raise_window(id)
    }

    /// Imports the scene in front-to-back order. The output origin is desktop
    /// logical; scale converts the shared window origin to output physical.
    /// Output rotation belongs to OutputCompositor. Any import failure rejects
    /// the complete snapshot. Elements retain their buffers until dropped.
    /// Select a registered output for display frames; None imports an offscreen scene.
    pub fn scene_render_elements<R>(
        &self,
        renderer: &mut R,
        output: Option<&WeakOutput>,
        output_origin: Point<i32, Logical>,
        scale: Scale<f64>,
    ) -> Result<Vec<SceneElement<R>>, R::Error>
    where
        R: AppearanceRenderer,
        R::TextureId: Send + Clone + 'static,
    {
        self.scene_render_elements_with_cursor(renderer, output, output_origin, scale, true)
    }

    pub(crate) fn scene_render_elements_with_cursor<R>(
        &self,
        renderer: &mut R,
        output: Option<&WeakOutput>,
        output_origin: Point<i32, Logical>,
        scale: Scale<f64>,
        cursor: bool,
    ) -> Result<Vec<SceneElement<R>>, R::Error>
    where
        R: AppearanceRenderer,
        R::TextureId: Send + Clone + 'static,
    {
        self.scene_render_elements_for_target(
            renderer,
            output,
            output_origin,
            scale,
            cursor,
            super::RenderTarget::Display,
        )
    }

    pub(crate) fn scene_render_elements_for_target<R>(
        &self,
        renderer: &mut R,
        output: Option<&WeakOutput>,
        output_origin: Point<i32, Logical>,
        scale: Scale<f64>,
        cursor: bool,
        render_target: super::RenderTarget,
    ) -> Result<Vec<SceneElement<R>>, R::Error>
    where
        R: AppearanceRenderer,
        R::TextureId: Send + Clone + 'static,
    {
        let target = output.map(|identity| {
            self.state
                .outputs
                .get(identity)
                .expect("render target is a registered output")
                .configuration
        });
        let overlays_visible = !self.session_locked()
            && (self.state.switcher.visible_on(output)
                || self.state.overview.visible_on(output)
                || self.state.snap_overlay.visible_on(output)
                || self.state.screenshot.is_active()
                || self.state.agent_spaces.view.is_some());
        let (programs, blur_programs) = self.scene_programs(renderer, overlays_visible)?;
        let mut elements = Vec::with_capacity(self.state.stacking.len().saturating_mul(4) + 8);
        if self.state.bell.active()
            && let Some(ring) =
                self.state
                    .bell_element::<R>(None, programs.as_ref(), output_origin, scale, output)
        {
            elements.push(SceneElement::Ring(ring));
        }
        let output_bounds = target.map(|config| {
            Rectangle::new(
                (config.location - output_origin)
                    .to_f64()
                    .to_physical(scale)
                    .to_i32_round(),
                config.bounds().size.to_physical(scale).to_i32_round(),
            )
        });
        let geometry = super::overlay::OverlayGeometry {
            origin: output_origin,
            scale,
            output: output_bounds,
            target: render_target,
        };
        let (agent_view, switcher) = if overlays_visible {
            let agent_view = self.agent_view_elements(
                renderer,
                target,
                output,
                geometry,
                programs.as_ref(),
                blur_programs.as_ref(),
            )?;
            let screenshot_overlay = if render_target == super::RenderTarget::Display {
                self.screenshot_overlay_elements(
                    renderer,
                    target,
                    output,
                    geometry,
                    programs.as_ref(),
                    blur_programs.as_ref(),
                )?
            } else {
                Vec::new()
            };
            if render_target == super::RenderTarget::Display
                && self.state.screenshot.is_active()
                && let Some(frozen) =
                    self.frozen_screenshot_elements(renderer, output, output_origin, scale)?
            {
                let mut result = screenshot_overlay;
                result.extend(frozen);
                return Ok(result);
            }
            let mut switcher = screenshot_overlay;
            switcher.extend(self.switcher_elements(
                renderer,
                output,
                geometry,
                programs.as_ref(),
                blur_programs.as_ref(),
            )?);
            switcher.extend(self.overview_elements(
                renderer,
                output,
                geometry,
                programs.as_ref(),
                blur_programs.as_ref(),
            )?);
            switcher.extend(self.snap_picker_elements(
                renderer,
                output,
                geometry,
                programs.as_ref(),
                blur_programs.as_ref(),
            )?);
            (agent_view, switcher)
        } else {
            (Vec::new(), Vec::new())
        };
        self.render_windows_elements(
            renderer,
            target,
            output,
            output_origin,
            scale,
            self.keyboard_focus().cloned(),
            render_target,
            programs,
            blur_programs,
            elements,
            switcher,
            agent_view,
            |visit| self.state.visit_scene_with_cursor(output, cursor, visit),
        )
    }

    pub(super) fn scene_programs<R: AppearanceRenderer>(
        &self,
        renderer: &mut R,
        overlays_visible: bool,
    ) -> Result<ScenePrograms<R>, R::Error>
    where
        R::TextureId: Send + Clone + 'static,
    {
        let style = self.state.appearance;
        let focus_ring = !self.state.client_window_decorations
            && style.focus_width > 0
            && (style.focus_color[3] > 0.
                || style.inactive_focus_color[3] > 0.
                || !self.state.focus_color_rules.is_empty());
        let programs = if style.corner_radius > 0
            || focus_ring
            || style.inactive_dim > 0.
            || self.state.shadow.enabled
            || self.state.bell.active()
            || overlays_visible
            || !self.state.tabs.is_empty()
            || !self.state.closing.is_empty()
            || self
                .state
                .windows
                .values()
                .any(|win| win.has_dock_opening() || win.clips_content_to_displayed_size())
        {
            Some(renderer.appearance_programs()?)
        } else {
            None
        };
        let blur_programs = if self
            .state
            .background
            .as_ref()
            .is_some_and(super::background::Background::available)
            && !self.session_locked()
        {
            renderer.blur_programs()?
        } else {
            None
        };
        Ok((programs, blur_programs))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_windows_elements<R>(
        &self,
        renderer: &mut R,
        target: Option<super::OutputConfiguration>,
        output_identity: Option<&WeakOutput>,
        output_origin: Point<i32, Logical>,
        scale: Scale<f64>,
        focused_window: Option<WindowId>,
        render_target: super::RenderTarget,
        programs: Option<R::Programs>,
        blur_programs: Option<R::BlurPrograms>,
        mut elements: Vec<SceneElement<R>>,
        mut switcher: Vec<SceneElement<R>>,
        mut agent_view: Vec<SceneElement<R>>,
        visit_scene: impl FnOnce(
            &mut dyn FnMut(SceneNode<'_>) -> ControlFlow<Result<(), R::Error>>,
        ) -> ControlFlow<Result<(), R::Error>>,
    ) -> Result<Vec<SceneElement<R>>, R::Error>
    where
        R: AppearanceRenderer,
        R::TextureId: Send + Clone + 'static,
    {
        let style = self.state.appearance;
        let focus_ring = !self.state.client_window_decorations
            && style.focus_width > 0
            && (style.focus_color[3] > 0.
                || style.inactive_focus_color[3] > 0.
                || !self.state.focus_color_rules.is_empty());
        let output_bounds = target.map(|config| {
            Rectangle::new(
                (config.location - output_origin)
                    .to_f64()
                    .to_physical(scale)
                    .to_i32_round(),
                config.bounds().size.to_physical(scale).to_i32_round(),
            )
        });
        let target_output_phys = target.map(|config| {
            let bounds = config.bounds();
            Rectangle::new(
                (bounds.loc - output_origin.to_f64()).to_physical(scale),
                bounds.size.to_physical(scale),
            )
        });
        let renderer_context = renderer.context_id().erased();
        let animate_placements = self.state.animate_placements();
        let bell_active = self.state.bell.active();
        let has_agent_view = self.state.agent_spaces.view.is_some();
        let shadow_cfg = self.state.shadow;
        let shell_host = self
            .state
            .agent_spaces
            .view
            .as_ref()
            .filter(|view| !view.chrome)
            .and_then(|view| view.host_window.as_ref());
        let geometry = super::overlay::OverlayGeometry {
            origin: output_origin,
            scale,
            output: output_bounds,
            target: render_target,
        };
        let mut visit = |node: SceneNode<'_>| -> ControlFlow<Result<(), R::Error>> {
            if !switcher.is_empty() && !matches!(node, SceneNode::Tree { cursor: true, .. }) {
                elements.append(&mut switcher);
            }
            match node {
                SceneNode::AgentView => {
                    elements.append(&mut agent_view);
                }
                SceneNode::Tabs {
                    window,
                    group,
                    window_rect,
                } => {
                    if let Err(error) = group.append_elements(
                        &self.state,
                        renderer,
                        &mut elements,
                        window,
                        window_rect,
                        geometry,
                        programs.as_ref().unwrap(),
                        blur_programs.as_ref(),
                    ) {
                        return ControlFlow::Break(Err(error));
                    }
                }
                SceneNode::Closing(closing) => {
                    if !closing.block_out.blocks(render_target) {
                        elements.extend(
                            closing
                                .elements::<R>(
                                    renderer,
                                    output_origin,
                                    scale,
                                    blur_programs.is_some(),
                                    style.corner_radius,
                                )
                                .into_iter()
                                .map(SceneElement::Window),
                        );
                    }
                }
                SceneNode::ClosingLayer(closing) => {
                    elements.extend(
                        closing
                            .elements::<R>(renderer, output_origin, scale)
                            .into_iter()
                            .map(SceneElement::Window),
                    );
                }
                SceneNode::Titlebar { .. } => {}
                SceneNode::Tree {
                    surface,
                    origin,
                    window,
                    layer,
                    decorate,
                    cursor,
                    ..
                } => {
                    let window_id = window.map(|win| &win.id);
                    if decorate
                        && bell_active
                        && let Some(ring) = self.state.bell_element::<R>(
                            window_id,
                            programs.as_ref(),
                            output_origin,
                            scale,
                            output_identity,
                        )
                    {
                        elements.push(SceneElement::Ring(ring));
                    }
                    let dock_opening =
                        decorate && animate_placements && window.unwrap().has_dock_opening();
                    let render_origin = if dock_opening {
                        window.unwrap().unwarped_surface_origin()
                    } else {
                        origin
                    };
                    let resize = if dock_opening {
                        window.unwrap().layout_content_scale()
                    } else if decorate {
                        window.unwrap().content_scale()
                    } else {
                        1.0.into()
                    };
                    let rect = if dock_opening {
                        window.unwrap().unwarped_appearance_rect()
                    } else if decorate {
                        window.unwrap().appearance_rect()
                    } else {
                        None
                    };
                    let clips_resize =
                        decorate && window.is_some_and(Window::clips_content_to_displayed_size);
                    let window_shape = rect
                        .map(|rect| Shape::new(rect, style.corner_radius, output_origin, scale));
                    let shape = window_shape.filter(|_| style.corner_radius > 0 || clips_resize);
                    let physical_scale: Scale<f64> =
                        (scale.x * resize.x, scale.y * resize.y).into();
                    let (tree_config, output) = if target.is_some() {
                        (target, output_bounds)
                    } else {
                        let cfg = self
                            .state
                            .surface_owner(surface)
                            .and_then(|owner| self.state.scene_owner_configuration(&owner));
                        let out = cfg.map(|config| {
                            Rectangle::new(
                                (config.location - output_origin)
                                    .to_f64()
                                    .to_physical(scale)
                                    .to_i32_round(),
                                config.bounds().size.to_physical(scale).to_i32_round(),
                            )
                        });
                        (cfg, out)
                    };
                    let animated_layer = layer
                        .and_then(|id| self.state.layer(id))
                        .filter(|ls| ls.animates_edge() && animate_placements && output.is_some());
                    let opacity = if dock_opening {
                        1.
                    } else if decorate {
                        let win = window.unwrap();
                        win.visual.opacity() * self.state.window_rule_opacity(&win.id)
                    } else if let Some(ls) = animated_layer {
                        ls.visual_opacity()
                    } else {
                        1.
                    };
                    let is_focused = window_id.is_some() && window_id == focused_window.as_ref();
                    let focus_weight = window.map_or(if is_focused { 1.0 } else { 0.0 }, |win| {
                        win.focus_weight(is_focused)
                    });
                    let blocked = window_id
                        .is_some_and(|id| self.state.window_blocked_for_id(id, render_target));
                    if blocked && !decorate {
                        return ControlFlow::Continue(());
                    }
                    if !blocked
                        && decorate
                        && !dock_opening
                        && style.inactive_dim > 0.
                        && window_id != shell_host
                        && let Some(dim_shape) = window_shape
                        && let Some(win) = window
                        && win.mode() == super::WindowMode::Normal
                    {
                        let dim_alpha =
                            (style.inactive_dim * (1.0 - focus_weight) * opacity).clamp(0.0, 1.0);
                        if dim_alpha > 0.005 {
                            let (dim_id, dim_commit) =
                                win.chrome.borrow_mut().dim_state(dim_shape, dim_alpha);
                            let dim_color = [0.0, 0.0, 0.0, dim_alpha];
                            if let Some(programs) = programs.as_ref() {
                                elements.push(SceneElement::Overlay(
                                    super::overlay::OverlayQuad::new(
                                        dim_id,
                                        dim_shape,
                                        dim_color,
                                        dim_commit,
                                        programs.clone(),
                                    ),
                                ));
                            } else {
                                elements.push(
                                    SolidColorRenderElement::new(
                                        dim_id,
                                        dim_shape.rect.to_i32_up(),
                                        dim_commit,
                                        dim_color,
                                        Kind::Unspecified,
                                    )
                                    .into(),
                                );
                            }
                        }
                    }
                    if blocked {
                        let win = window.unwrap();
                        if let Some(block_rect) = rect.or_else(|| {
                            win.displayed_size()
                                .map(|size| Rectangle::new(win.visual_location(), size))
                        }) {
                            let block_shape =
                                Shape::new(block_rect, style.corner_radius, output_origin, scale);
                            let block_color = [0.0, 0.0, 0.0, opacity];
                            if block_shape.radius > 0.
                                && let Some(programs) = programs.as_ref()
                            {
                                elements.push(SceneElement::Overlay(
                                    super::overlay::OverlayQuad::new(
                                        win.block_out_id.clone(),
                                        block_shape,
                                        block_color,
                                        CommitCounter::default(),
                                        programs.clone(),
                                    ),
                                ));
                            } else {
                                elements.push(
                                    SolidColorRenderElement::new(
                                        win.block_out_id.clone(),
                                        block_shape.rect.to_i32_up(),
                                        CommitCounter::default(),
                                        block_color,
                                        Kind::Unspecified,
                                    )
                                    .into(),
                                );
                            }
                        }
                    } else {
                        let group_window = decorate
                            && render_target == super::RenderTarget::Display
                            && animate_placements
                            && window.is_some_and(|win| {
                                !self.state.spaces.is_agent(win.space)
                                    && win.accepts_tab_collection()
                            });
                        let cache_key = if group_window
                            && !dock_opening
                            && blur_programs.is_none()
                            && let Some(viewport) = output
                        {
                            let win = window.unwrap();
                            let (
                                titlebar_loc,
                                titlebar_width_logical,
                                titlebar_corner_radius,
                                titlebar_focus_step,
                                titlebar_maximized,
                                titlebar_hovered,
                                titlebar_pressed,
                            ) = if win.titlebar_height > 0 {
                                let loc = (win.visual_location() - output_origin.to_f64())
                                    .to_physical(scale);
                                if let Some((w, r, fs, max, hov, prs)) = self
                                    .state
                                    .window_titlebar_dynamic_state(win, style.corner_radius)
                                {
                                    (loc, w, r, fs, max, hov, prs)
                                } else {
                                    (loc, 0, 0, 0, false, None, None)
                                }
                            } else {
                                (Point::from((0., 0.)), 0, 0, 0, false, None, None)
                            };
                            Some(super::transition::WindowImageKey {
                                context: renderer_context.clone(),
                                surface_generation: win.surface_generation,
                                metadata_generation: win.metadata_generation,
                                output_origin,
                                scale,
                                viewport,
                                render_origin,
                                resize,
                                shape,
                                opacity,
                                fullscreen: win.mode() == super::WindowMode::Fullscreen,
                                has_programs: programs.is_some(),
                                titlebar_height: win.titlebar_height,
                                titlebar_loc,
                                titlebar_width_logical,
                                titlebar_corner_radius,
                                titlebar_focus_step,
                                titlebar_maximized,
                                titlebar_hovered,
                                titlebar_pressed,
                                titlebar_style_revision: self.state.titlebar_style_revision,
                            })
                        } else {
                            None
                        };

                        if let Some(ref key) = cache_key
                            && let Some(cached) = window.unwrap().visual.cached_image::<R>(key)
                        {
                            if has_agent_view
                                && let Some(win_id) = window_id
                                && self
                                    .state
                                    .agent_spaces
                                    .view
                                    .as_ref()
                                    .is_some_and(|v| v.host_window.as_ref() == Some(win_id))
                            {
                                elements.append(&mut agent_view);
                            }
                            for surface in cached.live() {
                                elements.push(SceneElement::Window(surface));
                            }
                        } else {
                            let mut tree = Vec::with_capacity(2);
                            if decorate
                                && let Some(win) = window
                                && win.titlebar_height > 0
                            {
                                let outer_origin = if dock_opening {
                                    win.location.expect("scene window is placed").to_f64()
                                        + win.motion_offset()
                                } else {
                                    win.visual_location()
                                };
                                let titlebar_loc =
                                    (outer_origin - output_origin.to_f64()).to_physical(scale);
                                match self.state.window_titlebar_element(
                                    renderer,
                                    win,
                                    super::titlebar::TitlebarRenderParams {
                                        location: titlebar_loc,
                                        resize,
                                        scale,
                                        opacity,
                                        corner_radius: style.corner_radius,
                                    },
                                ) {
                                    Ok(Some(element)) => {
                                        tree.push((SceneElement::Decoration(element), None));
                                    }
                                    Ok(None) => {}
                                    Err(error) => return ControlFlow::Break(Err(error)),
                                }
                            }
                            if let Err(error) = self.append_surface_tree_render_elements(
                                surface,
                                renderer,
                                (
                                    (render_origin - output_origin.to_f64()).to_physical(scale),
                                    physical_scale,
                                ),
                                1.0,
                                &mut tree,
                                |states, element, location| {
                                    let view = element.view();
                                    let blur = blur_programs.clone().zip(output).and_then(
                                        |(programs, output)| {
                                            super::background::BlurElement::new(
                                                states,
                                                programs,
                                                super::background::Geometry {
                                                    surface: Rectangle::new(
                                                        location,
                                                        view.dst
                                                            .to_f64()
                                                            .to_physical(physical_scale),
                                                    ),
                                                    output,
                                                    scale: physical_scale,
                                                    shape,
                                                    opacity: element.alpha(),
                                                    kind: if cursor {
                                                        Kind::Cursor
                                                    } else {
                                                        Kind::Unspecified
                                                    },
                                                },
                                            )
                                        },
                                    );
                                    let surface = if decorate || animated_layer.is_some() {
                                        SceneElement::Rounded(RoundedSurface::new(
                                            element,
                                            programs.clone(),
                                            states,
                                            scale,
                                            SurfaceStyle {
                                                shape,
                                                resize,
                                                location,
                                                opacity,
                                            },
                                        ))
                                    } else if cursor {
                                        SceneElement::CursorSurface(element)
                                    } else {
                                        SceneElement::Surface(element)
                                    };
                                    (surface, blur)
                                },
                            ) {
                                return ControlFlow::Break(Err(error));
                            }
                            if decorate
                                && !dock_opening
                                && let Some(win_id) = window_id
                                && self
                                    .state
                                    .agent_spaces
                                    .view
                                    .as_ref()
                                    .is_some_and(|v| v.host_window.as_ref() == Some(win_id))
                            {
                                elements.append(&mut agent_view);
                            }
                            if (group_window
                                || (animated_layer.is_some()
                                    && render_target == super::RenderTarget::Display))
                                && !tree.is_empty()
                            {
                                let surfaces = tree
                                    .into_iter()
                                    .map(|(surface, blur)| {
                                        let layer = match surface {
                                            SceneElement::Rounded(surface) => {
                                                super::transition::WindowLayer::Surface(surface)
                                            }
                                            SceneElement::Decoration(decoration) => {
                                                super::transition::WindowLayer::Decoration(
                                                    decoration,
                                                )
                                            }
                                            _ => unreachable!(
                                                "a grouped root contains only rounded surfaces and titlebar decorations"
                                            ),
                                        };
                                        super::transition::WindowSurface { layer, blur }
                                    })
                                    .collect();
                                let image = super::transition::WindowImage::new(
                                    surfaces,
                                    programs.clone(),
                                    renderer.context_id().erased(),
                                    output_origin,
                                    scale,
                                    opacity,
                                    output.unwrap(),
                                );
                                if let Some(ls) = animated_layer {
                                    let size = with_renderer_surface_size(surface)
                                        .unwrap_or_else(|| (1, 1).into())
                                        .to_f64();
                                    ls.visual.remember(
                                        image.clone(),
                                        Rectangle::new(origin, size),
                                        false,
                                    );
                                    for surface in image.live() {
                                        let blur = surface.blur();
                                        elements.push(SceneElement::Window(surface));
                                        if let Some(blur) = blur {
                                            elements.push(SceneElement::Blur(blur));
                                        }
                                    }
                                } else {
                                    let win = window.unwrap();
                                    win.visual.remember_with_key(
                                        image.clone(),
                                        rect.unwrap_or_else(|| {
                                            Rectangle::new(
                                                win.visual_location(),
                                                win.displayed_size().unwrap(),
                                            )
                                        }),
                                        win.mode() == super::WindowMode::Fullscreen,
                                        cache_key,
                                    );
                                    if dock_opening
                                        && let Some(opening) = win.visual.opening.as_ref()
                                        && let Some((dock, edge, dock_style)) =
                                            opening.dock_target()
                                    {
                                        let dock_phys = Rectangle::new(
                                            (dock.loc - output_origin.to_f64()).to_physical(scale),
                                            dock.size.to_physical(scale),
                                        );
                                        let radius_phys =
                                            f64::from(style.corner_radius) * scale.x.min(scale.y);
                                        for surface in image.live_dock(
                                            dock_phys,
                                            edge,
                                            dock_style,
                                            opening.fade.rendered,
                                            opening.opacity(),
                                            radius_phys,
                                            opening.fade.revision,
                                        ) {
                                            elements.push(SceneElement::Window(surface));
                                        }
                                    } else {
                                        for surface in image.live() {
                                            let blur = surface.blur();
                                            elements.push(SceneElement::Window(surface));
                                            if let Some(blur) = blur {
                                                elements.push(SceneElement::Blur(blur));
                                            }
                                        }
                                    }
                                }
                            } else {
                                for (surface, blur) in tree {
                                    elements.push(surface);
                                    if let Some(blur) = blur {
                                        elements.push(SceneElement::Blur(blur));
                                    }
                                }
                            }
                        }
                    }
                    if let Some(window_shape) = window_shape {
                        let output_phys = if target.is_some() {
                            target_output_phys
                        } else {
                            tree_config.map(|config| {
                                let bounds = config.bounds();
                                Rectangle::new(
                                    (bounds.loc - output_origin.to_f64()).to_physical(scale),
                                    bounds.size.to_physical(scale),
                                )
                            })
                        };
                        let active_focus_color = window_id
                            .and_then(|id| self.state.window_rule_focus_color(id))
                            .unwrap_or(style.focus_color);
                        let ring_color = std::array::from_fn(|i| {
                            let u = style.inactive_focus_color[i];
                            let f = active_focus_color[i];
                            (u + (f - u) * focus_weight) * opacity
                        });
                        if let Some(win) = window
                            && ring_color[3] > 0.005
                            && window_id != shell_host
                            && focus_ring
                        {
                            let mut ring_style = style;
                            ring_style.focus_color = ring_color;
                            let ring = win.chrome.borrow_mut().ring(window_shape, ring_style);
                            if let Some(ring) = RingElement::new(
                                ring,
                                programs.as_ref().unwrap().clone(),
                                output_phys,
                            ) {
                                elements.push(SceneElement::Ring(ring));
                            }
                        }
                        if shadow_cfg.enabled
                            && !dock_opening
                            && let Some(win) = window
                            && win.mode() == super::WindowMode::Normal
                            && !(shadow_cfg.floating_only && win.tiled.is_some())
                        {
                            let has_csd_margin = win.native().is_some()
                                && win
                                    .content_geometry()
                                    .is_some_and(|g| g.loc.x > 0 || g.loc.y > 0);
                            if !has_csd_margin {
                                let blur = f64::from(shadow_cfg.unfocused_radius)
                                    + (f64::from(shadow_cfg.radius)
                                        - f64::from(shadow_cfg.unfocused_radius))
                                        * f64::from(focus_weight);
                                let color = std::array::from_fn(|i| {
                                    let u = shadow_cfg.unfocused_color[i];
                                    let f = shadow_cfg.color[i];
                                    (u + (f - u) * focus_weight) * opacity
                                });
                                if color[3] > 0.
                                    && (blur > 0.
                                        || shadow_cfg.spread > 0
                                        || shadow_cfg.offset_x != 0
                                        || shadow_cfg.offset_y != 0)
                                {
                                    let spec = ShadowSpec {
                                        blur,
                                        spread: f64::from(shadow_cfg.spread),
                                        offset_x: f64::from(shadow_cfg.offset_x),
                                        offset_y: f64::from(shadow_cfg.offset_y),
                                        color,
                                    };
                                    let shadow = win.chrome.borrow_mut().shadow(window_shape, spec);
                                    if let Some(shadow) = ShadowElement::new(
                                        shadow,
                                        programs.as_ref().unwrap().clone(),
                                        output_phys,
                                    ) {
                                        elements.push(SceneElement::Shadow(shadow));
                                    }
                                }
                            }
                        }
                    }
                }
                SceneNode::Backdrop {
                    buffer,
                    area,
                    alpha,
                    occludes_output,
                    ..
                } => {
                    if alpha > 0.0 {
                        elements.push(
                            SolidColorRenderElement::from_buffer(
                                buffer,
                                (area.loc - output_origin.to_f64())
                                    .to_physical(scale)
                                    .to_i32_round(),
                                scale,
                                alpha,
                                Kind::Unspecified,
                            )
                            .into(),
                        );
                    }
                    if occludes_output
                        && alpha >= 1.0
                        && target.is_some_and(|config| area.contains_rect(config.bounds()))
                    {
                        return ControlFlow::Break(Ok(()));
                    }
                }
            }
            ControlFlow::Continue(())
        };
        let result = visit_scene(&mut visit);
        if let ControlFlow::Break(result) = result {
            result?;
        }
        elements.append(&mut switcher);

        Ok(elements)
    }

    /// Finds the managed window associated with the frontmost input hit.
    /// Visual opacity does not imply input coverage.
    pub fn window_under(&self, point: Point<f64, Logical>) -> Option<WindowHit> {
        self.state.window_under(point)
    }
}

impl State {
    pub(super) fn raise_window(&mut self, id: &WindowId) -> bool {
        if self.session_lock.active()
            || !self
                .window(id)
                .is_some_and(|window| window.location.is_some())
        {
            return false;
        }
        let changed = self.raise_window_branch(&id.surface);
        if changed {
            self.refresh_pointer(smithay::backend::input::InputTime::now());
        }
        changed
    }

    pub(super) fn scene_windows<'a>(
        &'a self,
        output: Option<&WeakOutput>,
    ) -> impl DoubleEndedIterator<Item = &'a Window> + use<'a> {
        let stack = |ids: &'a [WindowId]| ids.iter().rev().map(|id| &self.windows[&id.surface]);
        let output = output.and_then(|identity| self.outputs.get(identity));
        let allow_promotion =
            output.is_none_or(|output| !self.foreground_fullscreen(&output.output));
        let promote_pinned = allow_promotion
            && (!self.pinned_windows.is_empty() || self.active_scratchpad.is_some());
        let promote_floating = allow_promotion && self.floating_above_tiled;
        let output_allows = move |window: &Window| {
            window.output.as_ref().is_some_and(|owner| match output {
                Some(output) => owner == &output.output,
                None => !self.foreground_fullscreen(owner),
            })
        };
        let pinned = move |window: &&Window| {
            promote_pinned && self.pinned_priority(window) && output_allows(window)
        };
        let floating = move |window: &&Window| {
            promote_floating
                && !pinned(window)
                && self.floating_priority(window)
                && output_allows(window)
        };
        let pinned_candidates: &[WindowId] = if promote_pinned { &self.stacking } else { &[] };
        let floating_candidates: &[WindowId] = if promote_floating {
            &self.stacking
        } else {
            &[]
        };
        stack(pinned_candidates)
            .filter(pinned)
            .chain(stack(floating_candidates).filter(floating))
            .chain(stack(&self.stacking).filter(move |window| !pinned(window) && !floating(window)))
    }
    pub(super) fn window_under(&self, point: Point<f64, Logical>) -> Option<WindowHit> {
        let hit = self.surface_under(point)?;
        let position = hit.transform().local(point);
        Some(WindowHit {
            window: hit.window?,
            surface: hit.surface.id(),
            position,
        })
    }

    pub(super) fn surface_under(&self, point: Point<f64, Logical>) -> Option<SurfaceHit> {
        self.surface_under_excluding(point, None)
    }

    pub(super) fn surface_under_excluding(
        &self,
        point: Point<f64, Logical>,
        excluded: Option<&WindowId>,
    ) -> Option<SurfaceHit> {
        match self.scene_hit(point, excluded, false).0? {
            SceneHit::Surface(hit) => Some(hit),
            SceneHit::Tab(_) | SceneHit::Titlebar { .. } => None,
        }
    }

    pub(super) fn divider_exposed_at(
        &self,
        point: Point<f64, Logical>,
        windows: &[WindowId],
    ) -> bool {
        match self.scene_hit(point, None, false).0 {
            None => true,
            Some(SceneHit::Tab(_) | SceneHit::Titlebar { .. }) => false,
            Some(SceneHit::Surface(hit)) => {
                if let Some(window) = &hit.window {
                    let mut root = hit.surface;
                    while let Some(parent) = smithay::wayland::compositor::get_parent(&root) {
                        root = parent;
                    }
                    root.id() == window.surface && windows.contains(window)
                } else {
                    matches!(
                        self.surface_owner(&hit.surface),
                        Some(SceneOwner::Layer(id))
                            if self.layer(&id).is_some_and(|layer| {
                                matches!(
                                    layer.native.with_cached_state(|state| state.layer),
                                    Layer::Background | Layer::Bottom
                                )
                            })
                    )
                }
            }
        }
    }

    pub(super) fn pointer_hit(&mut self, point: Point<f64, Logical>) -> Option<SurfaceHit> {
        if !self.pointer_grabbed() && self.snap_divider_blocks_pointer(point) {
            self.set_hovered_tab_strip(None);
            self.set_hovered_titlebar(None);
            return None;
        }
        let (hit, hovered) = self.scene_hit(point, None, !self.pointer_grabbed());
        self.set_hovered_tab_strip(hovered);
        match hit? {
            SceneHit::Surface(hit) => {
                self.set_hovered_titlebar(None);
                Some(hit)
            }
            SceneHit::Tab(_) => {
                self.set_hovered_titlebar(None);
                None
            }
            SceneHit::Titlebar { window, part } => {
                self.set_hovered_titlebar(Some((window, part)));
                None
            }
        }
    }

    pub(super) fn tab_under(
        &self,
        point: Point<f64, Logical>,
    ) -> Option<Option<super::WindowMapping>> {
        match self.scene_hit(point, None, false).0? {
            SceneHit::Tab(mapping) => Some(mapping),
            SceneHit::Surface(_) | SceneHit::Titlebar { .. } => None,
        }
    }

    pub(super) fn scene_hit(
        &self,
        point: Point<f64, Logical>,
        excluded: Option<&WindowId>,
        track_tab_hover: bool,
    ) -> (Option<SceneHit>, Option<(WindowId, Option<usize>)>) {
        let output = self
            .outputs
            .iter()
            .find(|output| output.configuration.bounds().contains(point))
            .map(|output| output.output.downgrade());
        let mut hovered = None;
        let hit = self.visit_scene(output.as_ref(), |node| {
            self.hit_test_tree(node, point, excluded, track_tab_hover, &mut hovered)
        });
        (hit.break_value().flatten(), hovered)
    }

    pub(super) fn hit_test_tree(
        &self,
        node: SceneNode<'_>,
        point: Point<f64, Logical>,
        excluded: Option<&WindowId>,
        track_tab_hover: bool,
        hovered: &mut Option<(WindowId, Option<usize>)>,
    ) -> ControlFlow<Option<SceneHit>> {
        match node {
            SceneNode::Tree {
                surface,
                origin,
                window,
                input: true,
                decorate,
                ..
            } => {
                let win_id = window.map(|win| &win.id);
                if win_id.is_some() && win_id == excluded {
                    return ControlFlow::Continue(());
                }
                if decorate
                    && let Some(win) = window
                    && (self.appearance.corner_radius > 0 || win.clips_content_to_displayed_size())
                    && let Some(rect) = win.appearance_rect()
                    && !Shape::contains(rect, self.appearance.corner_radius, point)
                {
                    return ControlFlow::Continue(());
                }
                let scale = if decorate {
                    window.unwrap().content_scale()
                } else {
                    1.0.into()
                };
                let relative = SurfaceTransform { origin, scale }.local(point);
                if decorate && let Some(win) = window {
                    if let Some(fast_rect) = win.cached_fast_hit_rect {
                        if fast_rect.to_f64().contains(relative) {
                            return ControlFlow::Break(Some(SceneHit::Surface(SurfaceHit {
                                surface: surface.clone(),
                                origin,
                                window: Some(win.id.clone()),
                                scale,
                            })));
                        }
                        return ControlFlow::Continue(());
                    }
                    if let Some(bbox) = win.cached_surface_bbox
                        && !bbox.to_f64().contains(relative)
                    {
                        return ControlFlow::Continue(());
                    }
                }
                if let Some((surface, offset)) = under_from_surface_tree(
                    surface,
                    relative,
                    (0, 0),
                    WindowSurfaceType::TOPLEVEL | WindowSurfaceType::SUBSURFACE,
                ) {
                    return ControlFlow::Break(Some(SceneHit::Surface(SurfaceHit {
                        surface,
                        origin: origin + offset.to_f64().upscale(scale),
                        window: win_id.cloned(),
                        scale,
                    })));
                }
            }
            SceneNode::Titlebar {
                window,
                rect,
                maximized,
            } if excluded != Some(&window.id) => {
                if !rect.contains(point) {
                    return ControlFlow::Continue(());
                }
                if self.appearance.corner_radius > 0
                    && let Some(outer_rect) = window.appearance_rect()
                    && !Shape::contains(outer_rect, self.appearance.corner_radius, point)
                {
                    return ControlFlow::Continue(());
                }
                if let Some(part) =
                    super::titlebar::hit_test(rect, &self.titlebar_style, maximized, point)
                {
                    return ControlFlow::Break(Some(SceneHit::Titlebar {
                        window: window.id.clone(),
                        part,
                    }));
                }
            }
            SceneNode::Tabs {
                window,
                group,
                window_rect,
            } if excluded != Some(window) => {
                let was_open = self
                    .hovered_tab_strip
                    .as_ref()
                    .is_some_and(|(id, _)| id == window);
                if let Some(row) = group.hit_test(window_rect, was_open, point) {
                    if track_tab_hover {
                        hovered.get_or_insert_with(|| (window.clone(), row));
                    }
                    let target = row.map(|idx| group.member(idx).clone());
                    return ControlFlow::Break(Some(SceneHit::Tab(target)));
                }
            }
            SceneNode::AgentView => {
                if let Some(layout) = self.resolve_agent_view_layout(None, true) {
                    let hits_dim = layout.view.mode != super::AgentViewMode::Preview
                        && layout.dim_area.is_some_and(|dim| dim.contains(point));
                    if layout.frame_rect.contains(point) || hits_dim {
                        return ControlFlow::Break(None);
                    }
                }
            }
            SceneNode::Backdrop {
                area, input: true, ..
            } if area.contains(point) => {
                return ControlFlow::Break(None);
            }
            _ => (),
        }
        ControlFlow::Continue(())
    }

    pub(super) fn visit_scene<B>(
        &self,
        output: Option<&WeakOutput>,
        visit: impl FnMut(SceneNode<'_>) -> ControlFlow<B>,
    ) -> ControlFlow<B> {
        self.visit_scene_with_cursor(output, true, visit)
    }

    fn visit_cursor_nodes<B>(
        &self,
        cursor: bool,
        mut visit: impl FnMut(SceneNode<'_>) -> ControlFlow<B>,
    ) -> ControlFlow<B> {
        if cursor
            && self.pointer_present
            && let super::CursorImage::Surface { surface, hotspot } = self.cursor_image()
        {
            visit(SceneNode::Tree {
                surface: &self.surfaces[surface],
                origin: self.pointer.current_location() - *hotspot,
                window: None,
                layer: None,
                input: false,
                decorate: false,
                cursor: true,
            })?;
        }
        if cursor {
            for (surface, origin) in self.tablets.surface_cursors() {
                visit(SceneNode::Tree {
                    surface: &self.surfaces[surface],
                    origin,
                    window: None,
                    layer: None,
                    input: false,
                    decorate: false,
                    cursor: true,
                })?;
            }
        }
        ControlFlow::Continue(())
    }

    fn visit_scene_with_cursor<B>(
        &self,
        identity: Option<&WeakOutput>,
        cursor: bool,
        mut visit: impl FnMut(SceneNode<'_>) -> ControlFlow<B>,
    ) -> ControlFlow<B> {
        self.visit_cursor_nodes(cursor, &mut visit)?;
        if self.session_lock.active() {
            for (surface, origin) in self.lock_surfaces() {
                if identity
                    .is_some_and(|identity| self.lock_surface_output(surface) != Some(identity))
                {
                    continue;
                }
                visit(SceneNode::Tree {
                    surface: surface.wl_surface(),
                    origin,
                    window: None,
                    layer: None,
                    input: true,
                    decorate: false,
                    cursor: false,
                })?;
            }
            return ControlFlow::Continue(());
        }
        if let Some((surface, origin, _)) = self.drag_icon() {
            visit(SceneNode::Tree {
                surface,
                origin,
                window: None,
                layer: None,
                input: false,
                decorate: false,
                cursor: false,
            })?;
        }
        let has_layers = !self.layers.surfaces.is_empty() || !self.layers.closing.is_empty();
        if has_layers {
            self.visit_closing_layers(Layer::Overlay, identity, &mut visit)?;
            for surface in self.scene_layers(Layer::Overlay, identity) {
                self.visit_scene_branch(
                    surface.native.wl_surface(),
                    surface.displayed_location().unwrap(),
                    None,
                    Some(&surface.id),
                    &mut visit,
                )?;
            }
            self.visit_top_layers(true, identity, &mut visit)?;
        }
        if self.input_method.has_popup()
            && let Some((window, popup, origin)) =
                self.window_input_popup_in_space(self.spaces.active(), identity)
        {
            visit(SceneNode::Tree {
                surface: popup,
                origin,
                window: Some(window),
                layer: None,
                input: true,
                decorate: false,
                cursor: false,
            })?;
        }
        let passive_top = has_layers
            && self
                .scene_layers(Layer::Top, identity)
                .any(|surface| !self.layer_above_fullscreen(surface));
        let mut fullscreen = if passive_top {
            self.windows
                .values()
                .filter(|window| {
                    identity.is_none_or(|identity| {
                        window
                            .output
                            .as_ref()
                            .is_some_and(|output| output == identity)
                    }) && self.window_output(window).is_some_and(|output| {
                        let output = output.configuration.bounds();
                        window
                            .fullscreen_area(output)
                            .is_some_and(|area| area.overlaps(output))
                    }) && window.is_mapped()
                        && window.location.is_some()
                        && !window.is_minimized()
                        && self.window_space_visible(window, identity)
                })
                .count()
                + self
                    .closing
                    .iter()
                    .filter(|closing| {
                        closing.is_fullscreen()
                            && identity
                                .is_none_or(|identity| closing.output.as_ref() == Some(identity))
                    })
                    .count()
        } else {
            0
        };
        if has_layers && fullscreen == 0 {
            self.visit_top_layers(false, identity, &mut visit)?;
        }
        if !self.session_lock.active()
            && self.agent_spaces.view.as_ref().is_some_and(|view| {
                view.mode != super::AgentViewMode::Detached && view.host_window.is_none()
            })
        {
            visit(SceneNode::AgentView)?;
        }
        if let Some(preview) = &self.move_preview {
            visit(SceneNode::Backdrop {
                buffer: &preview.buffer,
                area: preview.geometry.to_f64(),
                alpha: 1.0,
                occludes_output: false,
                fullscreen_boundary: false,
                input: false,
            })?;
        }
        for id in self.x11_override_redirect_order.iter().rev() {
            let entry = &self.x11_override_redirect[id];
            if !entry.mapped || entry.space != self.spaces.active() {
                continue;
            }
            if let Some(identity) = identity
                && let Some(out) = self.outputs.get(identity)
            {
                let size = smithay::backend::renderer::utils::with_renderer_surface_state(
                    &entry.surface,
                    |states| states.surface_size(),
                )
                .flatten()
                .unwrap_or_else(|| entry.window.bbox().size);
                if size.w > 0
                    && size.h > 0
                    && !Rectangle::new(entry.location.to_f64(), size.to_f64())
                        .overlaps(out.configuration.bounds())
                {
                    continue;
                }
            }
            visit(SceneNode::Tree {
                surface: &entry.surface,
                origin: entry.location.to_f64(),
                window: None,
                layer: None,
                input: true,
                decorate: false,
                cursor: false,
            })?;
        }
        // Keep the managed stack intact, including raised dialogs. Passive Top
        // layers sit below the lowest visible fullscreen branch; modal and
        // actively focused shell branches remain above it.
        self.visit_windows(identity, |node| {
            let boundary = match &node {
                SceneNode::Closing(closing) => closing.is_fullscreen(),
                SceneNode::Backdrop {
                    fullscreen_boundary,
                    ..
                } => *fullscreen_boundary,
                _ => false,
            };
            visit(node)?;
            if passive_top && boundary {
                fullscreen -= 1;
                if fullscreen == 0 {
                    self.visit_top_layers(false, identity, &mut visit)?;
                }
            }
            ControlFlow::Continue(())
        })?;
        if has_layers {
            for layer in [Layer::Bottom, Layer::Background] {
                self.visit_closing_layers(layer, identity, &mut visit)?;
                for surface in self.scene_layers(layer, identity) {
                    self.visit_scene_branch(
                        surface.native.wl_surface(),
                        surface.displayed_location().unwrap(),
                        None,
                        Some(&surface.id),
                        &mut visit,
                    )?;
                }
            }
        }
        ControlFlow::Continue(())
    }

    fn visit_closing_layers<B>(
        &self,
        layer: Layer,
        output: Option<&WeakOutput>,
        visit: &mut impl FnMut(SceneNode<'_>) -> ControlFlow<B>,
    ) -> ControlFlow<B> {
        for closing in self
            .layers
            .closing
            .iter()
            .rev()
            .filter(|closing| closing.layer == layer)
            .filter(|closing| {
                output.is_none_or(|identity| closing.output.as_ref() == Some(identity))
            })
        {
            visit(SceneNode::ClosingLayer(closing))?;
        }
        ControlFlow::Continue(())
    }

    fn visit_top_layers<B>(
        &self,
        above_fullscreen: bool,
        output: Option<&WeakOutput>,
        visit: &mut impl FnMut(SceneNode<'_>) -> ControlFlow<B>,
    ) -> ControlFlow<B> {
        if !above_fullscreen {
            self.visit_closing_layers(Layer::Top, output, visit)?;
        }
        for surface in self
            .scene_layers(Layer::Top, output)
            .filter(|surface| self.layer_above_fullscreen(surface) == above_fullscreen)
        {
            self.visit_scene_branch(
                surface.native.wl_surface(),
                surface.displayed_location().unwrap(),
                None,
                Some(&surface.id),
                visit,
            )?;
        }
        ControlFlow::Continue(())
    }

    fn visit_windows<B>(
        &self,
        output: Option<&WeakOutput>,
        visit: impl FnMut(SceneNode<'_>) -> ControlFlow<B>,
    ) -> ControlFlow<B> {
        self.visit_windows_in_space(self.spaces.active(), output, visit)
    }

    pub(super) fn window_visible_in_space(
        &self,
        window: &Window,
        space: super::SpaceId,
        output: Option<&WeakOutput>,
    ) -> bool {
        window.is_mapped()
            && !window.is_minimized()
            && window.location.is_some()
            && window.space == space
            && !self.window_scratchpad_hidden(window)
            && !self.tab_hidden(window)
            && !(window.output.is_none() && !self.outputs.is_empty())
            && output.is_none_or(|identity| {
                window
                    .output
                    .as_ref()
                    .is_some_and(|output| output == identity)
            })
    }

    pub(super) fn visit_windows_in_space<B>(
        &self,
        space: super::SpaceId,
        output: Option<&WeakOutput>,
        mut visit: impl FnMut(SceneNode<'_>) -> ControlFlow<B>,
    ) -> ControlFlow<B> {
        if space != self.spaces.active()
            && self.input_method.has_popup()
            && let Some((window, popup, origin)) = self.window_input_popup_in_space(space, output)
        {
            visit(SceneNode::Tree {
                surface: popup,
                origin,
                window: Some(window),
                layer: None,
                input: true,
                decorate: false,
                cursor: false,
            })?;
        }
        let has_closing = !self.closing.is_empty();
        for window in self.scene_windows(output) {
            if has_closing {
                for closing in self
                    .closing
                    .iter()
                    .rev()
                    .filter(|closing| closing.below.as_ref() == Some(&window.id))
                    .filter(|closing| {
                        output.is_none_or(|identity| closing.output.as_ref() == Some(identity))
                    })
                {
                    visit(SceneNode::Closing(closing))?;
                }
            }
            if !self.window_visible_in_space(window, space, output) {
                continue;
            }
            self.visit_scene_branch(
                window.surface(),
                window.surface_origin(),
                Some(window),
                None,
                &mut visit,
            )?;
            if let Some(buffer) = &window.mode.backdrop
                && let Some(output_config) = self
                    .window_output(window)
                    .map(|output| output.configuration)
                    .or_else(|| self.agent_spaces.configuration(window.space))
            {
                let area = window.fullscreen_area(output_config.bounds()).unwrap();
                let alpha = window.visual.opening.as_ref().map_or(1.0, |opening| {
                    (1.0 - opening.fade.rendered as f32).clamp(0.0, 1.0)
                });
                visit(SceneNode::Backdrop {
                    buffer,
                    area,
                    alpha,
                    occludes_output: alpha >= 1.0 && area.contains_rect(output_config.bounds()),
                    fullscreen_boundary: area.overlaps(output_config.bounds()),
                    input: true,
                })?;
            }
        }
        if has_closing {
            for closing in self
                .closing
                .iter()
                .rev()
                .filter(|closing| closing.below.is_none())
                .filter(|closing| {
                    output.is_none_or(|identity| closing.output.as_ref() == Some(identity))
                })
            {
                visit(SceneNode::Closing(closing))?;
            }
        }
        ControlFlow::Continue(())
    }

    fn visit_scene_branch<B>(
        &self,
        surface: &WlSurface,
        origin: Point<f64, Logical>,
        window: Option<&Window>,
        layer: Option<&super::layer::LayerId>,
        visit: &mut impl FnMut(SceneNode<'_>) -> ControlFlow<B>,
    ) -> ControlFlow<B> {
        if layer.is_some()
            && self.input_method.has_popup()
            && let Some((popup, origin)) = self.input_popup_for_owner(&surface.id())
        {
            visit(SceneNode::Tree {
                surface: popup,
                origin,
                window,
                layer: None,
                input: true,
                decorate: false,
                cursor: false,
            })?;
        }
        if !self.popups.is_empty() {
            for (popup, origin) in self.scene_popups(&surface.id()) {
                visit(SceneNode::Tree {
                    surface: popup.native.wl_surface(),
                    origin,
                    window,
                    layer: None,
                    input: true,
                    decorate: false,
                    cursor: false,
                })?;
            }
        }
        if let Some(win) = window {
            if !self.tabs.is_empty()
                && let Some((group, window_rect)) = self.tab_strip(win)
            {
                visit(SceneNode::Tabs {
                    window: &win.id,
                    group,
                    window_rect,
                })?;
            }
            if win.titlebar_height > 0
                && win
                    .visual
                    .opening
                    .as_ref()
                    .is_none_or(super::transition::Opening::accepts_input)
                && let Some(rect) = win.titlebar_logical_rect()
            {
                visit(SceneNode::Titlebar {
                    window: win,
                    rect,
                    maximized: win.mode() == super::WindowMode::Maximized,
                })?;
            }
        }
        visit(SceneNode::Tree {
            surface,
            origin,
            window,
            layer,
            input: window
                .and_then(|win| win.visual.opening.as_ref())
                .is_none_or(super::transition::Opening::accepts_input),
            decorate: window.is_some(),
            cursor: false,
        })
    }

    pub(super) fn surface_owner(&self, surface: &WlSurface) -> Option<SceneOwner> {
        let mut root = surface.clone();
        while let Some(parent) = smithay::wayland::compositor::get_parent(&root) {
            root = parent;
        }
        self.windows
            .get(&root.id())
            .map(|window| SceneOwner::Window(window.id.clone()))
            .or_else(|| {
                self.layers
                    .surfaces
                    .iter()
                    .find(|layer| layer.native.wl_surface() == &root)
                    .map(|layer| SceneOwner::Layer(layer.id.clone()))
            })
            .or_else(|| {
                self.popups
                    .get(&root.id())
                    .and_then(|popup| popup.owner.clone())
            })
    }

    pub(super) fn scene_owner_agent_space(&self, owner: &SceneOwner) -> Option<super::SpaceId> {
        match owner {
            SceneOwner::Window(id) => self
                .windows
                .get(&id.surface)
                .filter(|window| window.id == *id && self.agent_spaces.contains(window.space))
                .map(|window| window.space),
            SceneOwner::Layer(_) => None,
        }
    }

    pub(super) fn eligible_scene_owner(&self, owner: &SceneOwner) -> bool {
        if !self.outputs.is_empty() && self.scene_owner_configuration(owner).is_none() {
            return false;
        }
        match owner {
            SceneOwner::Window(id) => self.windows.get(&id.surface).is_some_and(|window| {
                window.id == *id
                    && window.mapped
                    && !window.is_minimized()
                    && window.location.is_some()
                    && window.surface().is_alive()
                    && (window
                        .native()
                        .is_some_and(|native| native.xdg_toplevel().is_alive())
                        || window.x11().is_some_and(|native| {
                            native.alive()
                                && native.input_model()
                                    != smithay::xwayland::xwm::WmInputModel::None
                        }))
            }),
            SceneOwner::Layer(id) => self.layer(id).is_some_and(|layer| {
                layer.mapped && layer.location.is_some() && layer.native.alive()
            }),
        }
    }

    pub(super) fn scene_owner_origin(&self, owner: &SceneOwner) -> Option<Point<f64, Logical>> {
        if !self.outputs.is_empty() && self.scene_owner_configuration(owner).is_none() {
            return None;
        }
        match owner {
            SceneOwner::Window(id) => self
                .windows
                .get(&id.surface)
                .filter(|window| window.id == *id && window.mapped && !window.is_minimized())
                .filter(|window| window.location.is_some())
                .map(|window| {
                    window.visual_location()
                        + Point::from((
                            0.0,
                            f64::from(window.titlebar_height) * window.content_scale().y,
                        ))
                }),
            SceneOwner::Layer(id) => self
                .layer(id)
                .filter(|layer| layer.mapped)
                .and_then(super::layer::Surface::displayed_location),
        }
    }

    pub(super) fn scene_owner_transform(&self, owner: &SceneOwner) -> Option<SurfaceTransform> {
        Some(SurfaceTransform {
            origin: self.scene_owner_origin(owner)?,
            scale: match owner {
                SceneOwner::Window(id) => self.windows.get(&id.surface)?.content_scale(),
                SceneOwner::Layer(_) => 1.0.into(),
            },
        })
    }

    pub(super) fn scene_owner_surface(&self, owner: &SceneOwner) -> Option<&WlSurface> {
        match owner {
            SceneOwner::Window(id) => self
                .windows
                .get(&id.surface)
                .filter(|window| window.id == *id)
                .map(|window| window.surface()),
            SceneOwner::Layer(id) => self.layer(id).map(|layer| layer.native.wl_surface()),
        }
    }

    pub(super) fn scene_owner_size(
        &self,
        owner: &SceneOwner,
    ) -> Option<smithay::utils::Size<i32, Logical>> {
        match owner {
            SceneOwner::Window(id) => self
                .windows
                .get(&id.surface)
                .filter(|window| window.id == *id)
                .and_then(Window::content_geometry)
                .map(|geometry| geometry.size),
            SceneOwner::Layer(id) => {
                with_renderer_surface_size(self.layer(id)?.native.wl_surface())
            }
        }
    }

    pub(super) fn place_window_geometry(&mut self, id: &WindowId, location: Point<i32, Logical>) {
        self.supersede_interaction(id);
        self.windows
            .get_mut(&id.surface)
            .unwrap()
            .floating
            .position_recovered = false;
        let animate = self.animate_placements();
        let previous = self.windows[&id.surface].location;
        self.place_arranged_window_geometry(id, location);
        let window = self.windows.get_mut(&id.surface).unwrap();
        if animate && let Some(previous) = previous {
            window.animate_from(previous, std::time::Instant::now(), self.animations.speed());
        } else if self.animations.enabled() {
            window.motion = None;
        } else {
            window.settle_motion();
        }
    }

    pub(super) fn place_arranged_window_geometry(
        &mut self,
        id: &WindowId,
        location: Point<i32, Logical>,
    ) {
        self.observe_window(id, super::WindowChange::Geometry);
        let animate = self.animate_placements();
        let inserted = self.windows[&id.surface].location.is_none();
        let is_agent = self.spaces.is_agent(self.windows[&id.surface].space);
        let launch_origin = if inserted
            && !is_agent
            && animate
            && self.windows[&id.surface].accepts_tab_collection()
        {
            self.launch_origin_for_surface(&id.surface)
                .map(|dock| (dock, self.dock_edge(&self.windows[&id.surface], dock)))
        } else {
            None
        };
        let dock_style = self.animations.dock();
        let window = self.windows.get_mut(&id.surface).unwrap();
        window.place_mode(location);
        if inserted {
            if !is_agent && animate && window.accepts_tab_collection() {
                window.visual.opening =
                    Some(launch_origin.map_or_else(Default::default, |(dock, edge)| {
                        super::transition::Opening::from_dock(dock, edge, dock_style)
                    }));
            }
            self.dialog_focus_dirty = true;
            // Insert below descendants that may already have placements.
            self.stacking.insert(0, id.clone());
            self.observe_order();
            self.raise_window_branch_order(&id.surface);
        }
        self.output_update = true;
    }

    pub(super) fn finish_window_placements<'a>(
        &mut self,
        windows: impl IntoIterator<Item = &'a WindowId>,
        inserted: bool,
    ) {
        let mut changed = false;
        let mut inserted_windows = Vec::new();
        for id in windows {
            changed = true;
            self.refresh_root_popups(&id.surface);
            self.refresh_window_suspension(&self.windows[&id.surface]);
            self.placed_x11(id);
            let surface = self.window(id).unwrap().surface().clone();
            self.refresh_output_tree(&surface);
            if inserted {
                inserted_windows.push(id.clone());
            }
        }
        for id in &inserted_windows {
            self.apply_pending_always_on_top(id);
        }
        if changed {
            self.refresh_input_popup();
            self.refresh_pointer(smithay::backend::input::InputTime::now());
        }
        if inserted {
            self.sync_x11_stacking();
        }
    }

    pub(super) fn raise_window_branch(&mut self, surface: &ObjectId) -> bool {
        let changed = self.raise_window_branch_order(surface);
        if changed {
            self.sync_x11_stacking();
        }
        changed
    }

    fn raise_window_branch_order(&mut self, surface: &ObjectId) -> bool {
        let windows = &self.windows;
        let in_branch = |candidate: &WindowId| window_in_branch(windows, candidate, surface);
        let Some(last_outside) = self.stacking.iter().rposition(|id| !in_branch(id)) else {
            return false;
        };
        if !self.stacking[..last_outside].iter().any(in_branch) {
            return false;
        }
        // Only the affected branch is retained temporarily, off the frame path.
        let raised: Vec<_> = self.stacking.extract_if(.., |id| in_branch(id)).collect();
        self.stacking.extend(raised);
        self.observe_order();
        self.output_update = true;
        true
    }
}

pub(super) fn window_in_branch(
    windows: &std::collections::HashMap<ObjectId, Window>,
    id: &WindowId,
    root: &ObjectId,
) -> bool {
    let mut window = &windows[&id.surface];
    loop {
        if &window.id.surface == root {
            return true;
        }
        let Some(parent) = &window.parent else {
            return false;
        };
        window = &windows[&parent.surface];
    }
}

pub(super) fn surface_geometry(surface: &super::WlSurface) -> Rectangle<i32, Logical> {
    let bounds = bbox_from_surface_tree(surface, (0, 0));
    with_states(surface, |states| {
        states
            .cached_state
            .get::<SurfaceCachedState>()
            .current()
            .geometry
    })
    .and_then(|geometry| geometry.intersection(bounds))
    .unwrap_or(bounds)
}

fn with_renderer_surface_size(surface: &WlSurface) -> Option<smithay::utils::Size<i32, Logical>> {
    smithay::backend::renderer::utils::with_renderer_surface_state(surface, |state| {
        state.view().map(|view| view.dst)
    })
    .flatten()
}
