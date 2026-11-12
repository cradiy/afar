use smithay::{
    backend::renderer::element::solid::SolidColorBuffer,
    utils::{Logical, Rectangle},
};

use super::super::{State, WaylandServer, WindowMapping};

pub(in super::super) struct MovePreview {
    owner: WindowMapping,
    pub geometry: Rectangle<i32, Logical>,
    pub buffer: SolidColorBuffer,
}

impl WaylandServer {
    /// Visual policy feedback for the currently authenticated pointer move.
    /// This neither changes placement nor participates in input hit-testing.
    pub fn set_window_move_preview(
        &mut self,
        preview: Option<(&WindowMapping, Rectangle<i32, Logical>)>,
    ) -> bool {
        let preview = preview.filter(|(owner, geometry)| {
            geometry.size.w > 0
                && geometry.size.h > 0
                && self
                    .window_pointer_move()
                    .is_some_and(|sample| sample.mapping() == **owner)
        });
        let Some((owner, geometry)) = preview else {
            return self.state.clear_move_preview();
        };
        let color = self.state.appearance.focus_color.map(|value| value * 0.25);
        if let Some(previous) = &mut self.state.move_preview {
            if previous.owner == *owner
                && previous.geometry == geometry
                && previous.buffer.color() == color.into()
            {
                return false;
            }
            previous.owner = owner.clone();
            previous.geometry = geometry;
            previous.buffer.update(geometry.size, color);
        } else {
            self.state.move_preview = Some(MovePreview {
                owner: owner.clone(),
                geometry,
                buffer: SolidColorBuffer::new(geometry.size, color),
            });
        }
        self.state.output_update = true;
        true
    }
}

impl State {
    pub(in super::super) fn clear_move_preview(&mut self) -> bool {
        let changed = self.move_preview.take().is_some();
        self.output_update |= changed;
        changed
    }
}
