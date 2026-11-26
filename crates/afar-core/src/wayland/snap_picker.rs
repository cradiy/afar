use smithay::{
    backend::renderer::{
        element::{Id, Kind, solid::SolidColorRenderElement},
        utils::CommitCounter,
    },
    output::WeakOutput,
    utils::{Logical, Point, Rectangle, Scale},
};

use super::{SceneElement, WaylandServer, appearance::AppearanceRenderer};

#[derive(Clone, PartialEq, Eq)]
pub struct SnapCell {
    pub tile: Rectangle<i32, Logical>,
    pub destination: Option<Rectangle<i32, Logical>>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct SnapPickerView {
    pub output: WeakOutput,
    pub panel: Rectangle<i32, Logical>,
    pub cells: Vec<SnapCell>,
    pub selected: Option<usize>,
    pub keyboard: bool,
}

pub(super) struct SnapOverlay {
    view: Option<SnapPickerView>,
    panel: Id,
    preview: Id,
    cells: Vec<Id>,
    revision: CommitCounter,
    pressed: Option<(Point<f64, Logical>, u32)>,
}

impl SnapOverlay {
    pub(super) fn clear(&mut self) -> bool {
        self.pressed = None;
        self.view.take().is_some()
    }
}

impl Default for SnapOverlay {
    fn default() -> Self {
        Self {
            view: None,
            panel: Id::new(),
            preview: Id::new(),
            cells: Vec::new(),
            revision: CommitCounter::default(),
            pressed: None,
        }
    }
}

impl WaylandServer {
    pub fn set_snap_picker(&mut self, view: Option<SnapPickerView>) -> bool {
        if self.state.snap_overlay.view == view {
            return false;
        }
        if let Some(view) = &view {
            self.state
                .snap_overlay
                .cells
                .resize_with(view.cells.len(), Id::new);
        }
        self.state.snap_overlay.revision.increment();
        self.state.snap_overlay.view = view;
        self.state.snap_overlay.pressed = None;
        self.state.output_update = true;
        true
    }

    pub fn snap_picker_press(&mut self, button: u32) -> bool {
        let Some(view) = self
            .state
            .snap_overlay
            .view
            .as_ref()
            .filter(|view| view.keyboard)
        else {
            return false;
        };
        let Some(location) = self.cursor_position() else {
            return false;
        };
        let inside = view.panel.to_f64().contains(location);
        self.state.snap_overlay.pressed = Some((location, button));
        inside
    }

    pub fn take_snap_picker_press(&mut self) -> Option<(Point<f64, Logical>, u32)> {
        self.state.snap_overlay.pressed.take()
    }

    pub(super) fn snap_picker_elements<R: AppearanceRenderer>(
        &self,
        output: Option<&WeakOutput>,
        origin: Point<i32, Logical>,
        scale: Scale<f64>,
    ) -> impl Iterator<Item = SceneElement<R>> + '_ {
        let overlay = &self.state.snap_overlay;
        let view = overlay
            .view
            .as_ref()
            .filter(|view| output == Some(&view.output) && !self.session_locked());
        view.into_iter().flat_map(move |view| {
            let solid = move |id: &Id, area: Rectangle<i32, Logical>, color| {
                SolidColorRenderElement::new(
                    id.clone(),
                    Rectangle::new(area.loc.to_f64() - origin.to_f64(), area.size.to_f64())
                        .to_physical(scale)
                        .to_i32_round(),
                    overlay.revision,
                    color,
                    Kind::Unspecified,
                )
                .into()
            };
            let tiles = view.cells.iter().zip(&overlay.cells).enumerate().map(
                move |(index, (cell, id))| {
                    let color = match (view.selected == Some(index), cell.destination.is_some()) {
                        (true, true) => [0.58, 0.46, 0.84, 1.],
                        (false, true) => [0.24, 0.26, 0.32, 1.],
                        (_, false) => [0.13, 0.14, 0.17, 1.],
                    };
                    solid(id, cell.tile, color)
                },
            );
            let preview = view
                .selected
                .and_then(|index| view.cells.get(index)?.destination)
                .map(|area| solid(&overlay.preview, area, [0.13, 0.10, 0.23, 0.29]));
            tiles
                .chain([solid(&overlay.panel, view.panel, [0.08, 0.09, 0.12, 1.])])
                .chain(preview)
        })
    }
}
