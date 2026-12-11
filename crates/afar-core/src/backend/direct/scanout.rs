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
    kms::{CursorPlaneSlot, DirectScanoutFrame, OverlayPlaneSlot},
};
use crate::wayland::SceneElement;
use smithay::utils::Buffer as BufferCoord;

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

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct OverlayCandidate {
    pub(super) index: usize,
    pub(super) src: Rectangle<f64, BufferCoord>,
    pub(super) dst: Rectangle<i32, Physical>,
    pub(super) transform: Transform,
    pub(super) alpha: f32,
    pub(super) use_opaque: bool,
}

/// Evaluates whether `elements[index]` fits inside the CRTC bounds without
/// framebuffer effects or occlusion by front elements, making it safe to
/// promote to a hardware overlay plane above the composited primary plane.
pub(super) fn classify_overlay_candidate_at<E: Element>(
    elements: &[E],
    index: usize,
    output_size: Size<i32, Physical>,
    scale: Scale<f64>,
    output_transform: Transform,
) -> Option<OverlayCandidate> {
    if output_transform != Transform::Normal || output_size.w <= 0 || output_size.h <= 0 {
        return None;
    }
    let element = elements.get(index)?;
    if element.transform() != Transform::Normal
        || element.alpha() < 1.0
        || element.is_framebuffer_effect()
    {
        return None;
    }
    let output_bounds = Rectangle::from_size(output_size);
    let dst = element.geometry(scale);
    if dst.size.w <= 0 || dst.size.h <= 0 || !output_bounds.contains_rect(dst) {
        return None;
    }
    let src = element.src();
    if src.size.w <= 0.0 || src.size.h <= 0.0 || src.loc.x < 0.0 || src.loc.y < 0.0 {
        return None;
    }
    let occluded_by_front = elements[..index]
        .iter()
        .any(|above| above.geometry(scale).intersection(dst).is_some());
    if occluded_by_front {
        return None;
    }
    let use_opaque = element
        .opaque_regions(scale)
        .iter()
        .any(|rect| rect.contains_rect(dst));
    Some(OverlayCandidate {
        index,
        src,
        dst,
        transform: Transform::Normal,
        alpha: 1.0,
        use_opaque,
    })
}

pub(super) struct PreparedOverlay {
    pub(super) index: usize,
    pub(super) elem_id: Id,
    pub(super) dst: Rectangle<i32, Physical>,
    pub(super) slot: OverlayPlaneSlot,
    pub(super) changed: bool,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn try_prepare_overlay_plane(
    kms: &KmsDevice<GbmFrame>,
    id: &KmsOutputId,
    graphics: &mut DeviceRenderer,
    elements: &[&SceneElement<GlesRenderer>],
    output_size: Size<i32, Physical>,
    scale: Scale<f64>,
    output_transform: Transform,
    primary_fb: smithay::reexports::drm::control::framebuffer::Handle,
    cursor_plane: Option<&CursorPlaneSlot>,
) -> Option<PreparedOverlay> {
    if !kms.has_overlay_plane(id) {
        return None;
    }
    for (index, element) in elements.iter().enumerate() {
        let Some(candidate) =
            classify_overlay_candidate_at(elements, index, output_size, scale, output_transform)
        else {
            continue;
        };
        let buffer = match element.underlying_storage(graphics.renderer()) {
            Some(UnderlyingStorage::Wayland(buffer)) => buffer.clone(),
            _ => continue,
        };
        let Ok(dmabuf) = get_dmabuf(&buffer) else {
            continue;
        };
        let format = dmabuf.format();
        if format.modifier == Modifier::Invalid {
            continue;
        }
        let buf_size = dmabuf.size();
        if candidate.src.loc.x + candidate.src.size.w > f64::from(buf_size.w) + 1e-3
            || candidate.src.loc.y + candidate.src.size.h > f64::from(buf_size.h) + 1e-3
        {
            continue;
        }
        if !kms.overlay_plane_supports_format(id, format) {
            continue;
        }
        let elem_id = element.id().clone();
        let key = (elem_id.clone(), element.current_commit());
        if let Some(current) = kms.current_overlay_slot(id)
            && current.matches_params(
                &key,
                candidate.src,
                candidate.dst,
                candidate.transform,
                candidate.alpha,
            )
        {
            if kms
                .test_overlay_plane(id, primary_fb, current, cursor_plane)
                .is_err()
            {
                continue;
            }
            return Some(PreparedOverlay {
                index: candidate.index,
                elem_id,
                dst: candidate.dst,
                slot: current.clone(),
                changed: false,
            });
        }
        let Ok(fb) = framebuffer_from_dmabuf(
            kms.device_fd(),
            graphics.allocator().gbm(),
            dmabuf,
            candidate.use_opaque,
            false,
        ) else {
            continue;
        };
        let slot = OverlayPlaneSlot::new(
            fb,
            buffer,
            kms.probe().clone(),
            candidate.src,
            candidate.dst,
            candidate.transform,
            candidate.alpha,
            key,
        );
        if kms
            .test_overlay_plane(id, primary_fb, &slot, cursor_plane)
            .is_err()
        {
            continue;
        }
        return Some(PreparedOverlay {
            index: candidate.index,
            elem_id,
            dst: candidate.dst,
            slot,
            changed: true,
        });
    }
    None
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
        DirectScanoutDecision, OverlayCandidate, classify_direct_scanout_candidate,
        classify_overlay_candidate_at, synthesize_zero_copy_states,
    };

    fn first_overlay_candidate<E: Element>(
        elements: &[E],
        mode: Size<i32, Physical>,
        scale: Scale<f64>,
        transform: Transform,
    ) -> Option<OverlayCandidate> {
        (0..elements.len())
            .find_map(|index| classify_overlay_candidate_at(elements, index, mode, scale, transform))
    }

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

    #[test]
    fn overlay_candidate_promotes_unobstructed_subregion_and_skips_occluded_or_clipped_elements() {
        let mode: Size<i32, Physical> = (1920, 1080).into();
        let scale = Scale::from(1.0);

        let mut panel = fullscreen_stub((1920, 32), true);
        panel.dst = Rectangle::new((0, 0).into(), (1920, 32).into());

        let mut video = fullscreen_stub((1280, 720), true);
        video.dst = Rectangle::new((100, 100).into(), (1280, 720).into());

        let mut popup = fullscreen_stub((300, 200), true);
        popup.dst = Rectangle::new((200, 150).into(), (300, 200).into());

        // Non-overlapping top panel does not block promoting the unobstructed video below it
        // when panel itself is skipped (e.g. SHM) or if video is checked after non-overlapping front.
        assert_eq!(
            first_overlay_candidate(&[&panel, &video], mode, scale, Transform::Normal),
            Some(OverlayCandidate {
                index: 0,
                src: panel.src,
                dst: panel.dst,
                transform: Transform::Normal,
                alpha: 1.0,
                use_opaque: true,
            })
        );

        // When front element is semi-transparent (ineligible) and overlaps `video`, `video`
        // MUST NOT be promoted above it.
        let mut translucent_popup = popup;
        translucent_popup.alpha = 0.8;
        assert_eq!(
            first_overlay_candidate(&[&translucent_popup, &video], mode, scale, Transform::Normal),
            None
        );

        // When front ineligible element does NOT overlap `video`, `video` IS eligible!
        let mut translucent_panel = panel;
        translucent_panel.alpha = 0.9;
        assert_eq!(
            first_overlay_candidate(&[&translucent_panel, &video], mode, scale, Transform::Normal),
            Some(OverlayCandidate {
                index: 1,
                src: video.src,
                dst: video.dst,
                transform: Transform::Normal,
                alpha: 1.0,
                use_opaque: true,
            })
        );

        // Partially offscreen element is rejected for overlay promotion.
        let mut clipped = video;
        clipped.dst = Rectangle::new((1000, 500).into(), (1280, 720).into());
        assert_eq!(
            first_overlay_candidate(&[&clipped], mode, scale, Transform::Normal),
            None
        );
    }
}
