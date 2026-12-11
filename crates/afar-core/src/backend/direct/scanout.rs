use std::collections::HashMap;

use smithay::{
    backend::{
        allocator::{Buffer as _, Modifier},
        drm::gbm::framebuffer_from_dmabuf,
        renderer::{
            element::{
                Element, Id, RenderElement, RenderElementPresentationState, RenderElementState,
                RenderElementStates, UnderlyingStorage,
            },
            gles::GlesRenderer,
            utils::CommitCounter,
        },
    },
    utils::{Physical, Rectangle, Scale, Size, Transform},
    wayland::dmabuf::get_dmabuf,
};

use super::super::{
    DeviceRenderer, GbmFrame, KmsDevice, KmsOutputId,
    kms::{CursorPlaneSlot, DirectScanoutFrame},
};
use crate::wayland::SceneElement;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DirectScanoutDecision {
    pub(super) use_opaque: bool,
}

/// Evaluates whether the frontmost primary-plane element covers the entire CRTC 1:1
/// and can safely bypass GPU composition via DRM primary-plane direct scanout.
pub(super) fn classify_direct_scanout_candidate<E: Element>(
    primary_elements: &[E],
    output_size: Size<i32, Physical>,
    scale: Scale<f64>,
    output_transform: Transform,
    second_is_fullscreen_backdrop: bool,
) -> Option<DirectScanoutDecision> {
    if output_transform != Transform::Normal || output_size.w <= 0 || output_size.h <= 0 {
        return None;
    }
    let first = primary_elements.first()?;
    let output_bounds = Rectangle::from_size(output_size);
    if first.transform() != Transform::Normal
        || first.alpha() < 1.0
        || first.is_framebuffer_effect()
        || first.geometry(scale) != output_bounds
    {
        return None;
    }
    let src = first.src();
    if src.loc.x.abs() > 1e-3
        || src.loc.y.abs() > 1e-3
        || (src.size.w - f64::from(output_size.w)).abs() > 1e-3
        || (src.size.h - f64::from(output_size.h)).abs() > 1e-3
    {
        return None;
    }

    let opaque = first.opaque_regions(scale);
    let fully_opaque = opaque
        .iter()
        .any(|rect| rect.contains_rect(output_bounds));
    if fully_opaque {
        return Some(DirectScanoutDecision { use_opaque: true });
    }
    if primary_elements.len() == 1 || (primary_elements.len() == 2 && second_is_fullscreen_backdrop)
    {
        return Some(DirectScanoutDecision { use_opaque: true });
    }
    None
}

pub(super) fn synthesize_zero_copy_states(
    primary_id: Id,
    output_size: Size<i32, Physical>,
) -> RenderElementStates {
    let visible_area = usize::try_from(output_size.w)
        .ok()
        .and_then(|w| usize::try_from(output_size.h).ok()?.checked_mul(w))
        .unwrap_or(0);
    let mut states = HashMap::with_capacity(1);
    states.insert(
        primary_id,
        RenderElementState {
            visible_area,
            presentation_state: RenderElementPresentationState::ZeroCopy,
            needs_capture: false,
        },
    );
    RenderElementStates { states }
}

pub(super) enum DirectScanoutOutcome {
    Unchanged {
        states: RenderElementStates,
    },
    Prepared {
        frame: DirectScanoutFrame,
        key: (Id, CommitCounter),
        states: RenderElementStates,
    },
}

#[allow(clippy::too_many_arguments)]
pub(super) fn try_prepare_direct_scanout(
    kms: &KmsDevice<GbmFrame>,
    id: &KmsOutputId,
    graphics: &mut DeviceRenderer,
    primary_elements: &[&SceneElement<GlesRenderer>],
    output_size: Size<i32, Physical>,
    scale: Scale<f64>,
    output_transform: Transform,
    cursor_plane: Option<&CursorPlaneSlot>,
    last_direct_scanout: Option<&(Id, CommitCounter)>,
) -> Option<DirectScanoutOutcome> {
    let output_bounds = Rectangle::from_size(output_size);
    let second_is_fullscreen_backdrop = primary_elements.get(1).is_some_and(|el| {
        matches!(el, SceneElement::Backdrop(_))
            && el.alpha() >= 1.0
            && el.geometry(scale).contains_rect(output_bounds)
    });
    let decision = classify_direct_scanout_candidate(
        primary_elements,
        output_size,
        scale,
        output_transform,
        second_is_fullscreen_backdrop,
    )?;

    let first = primary_elements[0];
    let elem_id = first.id().clone();
    let elem_commit = first.current_commit();

    if last_direct_scanout == Some(&(elem_id.clone(), elem_commit))
        && kms.current_framebuffer(id).is_some()
    {
        return Some(DirectScanoutOutcome::Unchanged {
            states: synthesize_zero_copy_states(elem_id, output_size),
        });
    }

    let buffer = match first.underlying_storage(graphics.renderer())? {
        UnderlyingStorage::Wayland(buffer) => buffer.clone(),
        _ => return None,
    };
    let dmabuf = get_dmabuf(&buffer).ok()?;
    let format = dmabuf.format();
    if format.modifier == Modifier::Invalid {
        return None;
    }
    if dmabuf.size() != (output_size.w, output_size.h).into() {
        return None;
    }
    if !kms.primary_plane_supports_format(id, format) {
        return None;
    }
    let fb = framebuffer_from_dmabuf(
        kms.device_fd(),
        graphics.allocator().gbm(),
        dmabuf,
        decision.use_opaque,
        false,
    )
    .ok()?;
    if kms
        .test_direct_scanout(id, *fb.as_ref(), cursor_plane)
        .is_err()
    {
        return None;
    }

    let frame = DirectScanoutFrame::new(fb, buffer, kms.probe().clone());
    Some(DirectScanoutOutcome::Prepared {
        frame,
        key: (elem_id.clone(), elem_commit),
        states: synthesize_zero_copy_states(elem_id, output_size),
    })
}

#[cfg(test)]
mod tests {
    use smithay::{
        backend::renderer::{
            element::{Element, Id, Kind, RenderElementPresentationState},
            utils::{CommitCounter, OpaqueRegions},
        },
        utils::{Buffer as BufferCoord, Physical, Rectangle, Scale, Size, Transform},
    };

    use super::{
        DirectScanoutDecision, classify_direct_scanout_candidate, synthesize_zero_copy_states,
    };

    struct StubElement {
        id: Id,
        src: Rectangle<f64, BufferCoord>,
        dst: Rectangle<i32, Physical>,
        transform: Transform,
        alpha: f32,
        opaque: bool,
    }

    impl Element for StubElement {
        fn id(&self) -> &Id {
            &self.id
        }
        fn current_commit(&self) -> CommitCounter {
            CommitCounter::default()
        }
        fn src(&self) -> Rectangle<f64, BufferCoord> {
            self.src
        }
        fn geometry(&self, _scale: Scale<f64>) -> Rectangle<i32, Physical> {
            self.dst
        }
        fn transform(&self) -> Transform {
            self.transform
        }
        fn opaque_regions(&self, _scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
            if self.opaque {
                OpaqueRegions::from_slice(&[self.dst])
            } else {
                OpaqueRegions::default()
            }
        }
        fn alpha(&self) -> f32 {
            self.alpha
        }
        fn kind(&self) -> Kind {
            Kind::Unspecified
        }
    }

    fn fullscreen_stub(size: (i32, i32), opaque: bool) -> StubElement {
        StubElement {
            id: Id::new(),
            src: Rectangle::from_size((f64::from(size.0), f64::from(size.1)).into()),
            dst: Rectangle::from_size(size.into()),
            transform: Transform::Normal,
            alpha: 1.0,
            opaque,
        }
    }

    #[test]
    fn direct_scanout_accepts_exact_fullscreen_and_backdrop_and_rejects_overlays_or_scaling() {
        let mode: Size<i32, Physical> = (1920, 1080).into();
        let scale = Scale::from(1.0);

        // Exact 1:1 opaque fullscreen surface is eligible even with windows occluded behind it.
        let opaque_fs = fullscreen_stub((1920, 1080), true);
        let behind = fullscreen_stub((1920, 1080), true);
        assert_eq!(
            classify_direct_scanout_candidate(&[&opaque_fs, &behind], mode, scale, Transform::Normal, false),
            Some(DirectScanoutDecision { use_opaque: true })
        );

        // Non-opaque fullscreen game backed only by fullscreen opaque backdrop is eligible.
        let argb_fs = fullscreen_stub((1920, 1080), false);
        assert_eq!(
            classify_direct_scanout_candidate(&[&argb_fs, &behind], mode, scale, Transform::Normal, true),
            Some(DirectScanoutDecision { use_opaque: true })
        );
        // Non-opaque surface over an arbitrary non-backdrop window must compose instead.
        assert_eq!(
            classify_direct_scanout_candidate(&[&argb_fs, &behind], mode, scale, Transform::Normal, false),
            None
        );

        // Partial overlay in front (element 0) rejects direct scanout cleanly.
        let mut overlay = fullscreen_stub((400, 100), true);
        overlay.dst = Rectangle::new((20, 20).into(), (400, 100).into());
        assert_eq!(
            classify_direct_scanout_candidate(&[&overlay, &opaque_fs], mode, scale, Transform::Normal, false),
            None
        );

        // Scaled buffer (src != dst) or rotated output rejects direct scanout.
        let mut scaled = fullscreen_stub((1920, 1080), true);
        scaled.src = Rectangle::from_size((960.0, 540.0).into());
        assert_eq!(
            classify_direct_scanout_candidate(&[&scaled], mode, scale, Transform::Normal, false),
            None
        );
        assert_eq!(
            classify_direct_scanout_candidate(&[&opaque_fs], mode, scale, Transform::_90, false),
            None
        );

        // Synthesized ZeroCopy states mark the fullscreen element presented with full area.
        let states = synthesize_zero_copy_states(opaque_fs.id.clone(), mode);
        let st = states.element_render_state(opaque_fs.id).unwrap();
        assert_eq!(st.presentation_state, RenderElementPresentationState::ZeroCopy);
        assert_eq!(st.visible_area, 1920 * 1080);
    }
}
