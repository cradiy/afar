use std::collections::HashMap;

use smithay::{
    input::{
        Seat,
        keyboard::{KeymapFile, ModifiersState},
    },
    output::WeakOutput,
    reexports::wayland_server::DisplayHandle,
    utils::{Logical, Point, Rectangle},
    wayland::{
        compositor::get_parent,
        input_method::{
            InputMethodHandler, InputMethodManagerState, InputMethodSeat, PopupSurface,
        },
        text_input::{TextInputActivation, TextInputManagerState, TextInputSeat},
        virtual_keyboard::{VirtualKeyboardDevice, VirtualKeyboardManagerState},
    },
};

use super::{
    ClientState, ObjectId, PopupId, Resource, SpaceId, State, Window, WlSurface, scene::SceneOwner,
};

mod keyboard;
pub(super) use keyboard::VirtualKeys;

pub(super) struct InputMethod {
    _text: TextInputManagerState,
    _method: InputMethodManagerState,
    _virtual_keyboard: VirtualKeyboardManagerState,
    pub focus: Option<ObjectId>,
    had_instance: bool,
    popup: Option<InputPopup>,
    /// Persistent `PopupSurface` deferred when `new_popup` ran before its
    /// parent surface had an eligible scene role (for example an unplaced
    /// window or unmapped `xdg_popup`). Promoted automatically once eligible.
    deferred_popup: Option<PopupSurface>,
    /// Preserves `generation` across in-place same-parent reactivations
    /// (`enable + commit` without focus loss or deactivation) so in-flight
    /// frame callbacks remain valid. Cleared on every real deactivation or
    /// focus transition.
    reusable_session: Option<InputPopupId>,
    generation: u64,
    pub physical_keymap: KeymapFile,
    pub devices: HashMap<VirtualKeyboardDevice, VirtualKeys>,
    pub physical_modifiers: ModifiersState,
    pub virtual_state: bool,
    pub(super) suspended_grab: Option<smithay::wayland::input_method::InputMethodKeyboardGrab>,
    pub pointer_dirty: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct InputPopupId {
    role: ObjectId,
    parent: ObjectId,
    generation: u64,
}

enum ParentRole {
    Root(SceneOwner),
    Popup(PopupId),
}

struct InputPopup {
    native: PopupSurface,
    id: InputPopupId,
    parent_role: ParentRole,
    owner: SceneOwner,
    sent_rectangle: Option<Rectangle<i32, Logical>>,
    origin: Option<Point<f64, Logical>>,
}

impl InputMethod {
    pub fn new(display: &DisplayHandle, physical_keymap: KeymapFile) -> Self {
        Self {
            _text: TextInputManagerState::new::<State>(display),
            _method: InputMethodManagerState::new::<State, _>(
                display,
                ClientState::is_unrestricted,
            ),
            _virtual_keyboard: VirtualKeyboardManagerState::new::<State, _>(
                display,
                ClientState::is_unrestricted,
            ),
            focus: None,
            had_instance: false,
            popup: None,
            deferred_popup: None,
            reusable_session: None,
            generation: 0,
            physical_keymap,
            devices: HashMap::new(),
            physical_modifiers: ModifiersState::default(),
            virtual_state: false,
            suspended_grab: None,
            pointer_dirty: false,
        }
    }
    pub(super) fn has_popup(&self) -> bool {
        self.popup.is_some()
    }
}

impl State {
    fn input_popup_role(&self, parent: &WlSurface) -> Option<(ParentRole, SceneOwner)> {
        let mut root = parent.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        if let Some(window) = self
            .windows
            .get(&root.id())
            .filter(|window| window.mapped && !window.is_minimized() && window.location.is_some())
        {
            return Some((
                ParentRole::Root(SceneOwner::Window(window.id.clone())),
                SceneOwner::Window(window.id.clone()),
            ));
        }
        if let Some(layer) = self
            .layers
            .surfaces
            .iter()
            .find(|layer| layer.native.wl_surface() == &root && layer.mapped)
        {
            let owner = SceneOwner::Layer(layer.id.clone());
            return Some((ParentRole::Root(owner.clone()), owner));
        }
        self.popups.get(&root.id()).and_then(|popup| {
            self.popup_location(popup.id())?;
            Some((ParentRole::Popup(popup.id().clone()), popup.owner.clone()?))
        })
    }

    fn input_popup_session_live(&self, popup: &InputPopup) -> bool {
        if self.session_lock.active()
            || self.input_method.focus.as_ref() != Some(&popup.id.parent)
            || !popup.native.alive()
        {
            return false;
        }
        let mut active = self.text_input_v1_active_on(&popup.id.parent);
        self.seat.text_input().with_active_text_input(|_, parent| {
            active = active || parent.id() == popup.id.parent;
        });
        if !active {
            return false;
        }
        match &popup.parent_role {
            ParentRole::Root(id) => self.eligible_scene_owner(id),
            ParentRole::Popup(id) => self.popup_location(id).is_some(),
        }
    }

    fn scene_owner_visible_on(&self, owner: &SceneOwner, output: Option<&WeakOutput>) -> bool {
        match owner {
            SceneOwner::Window(id) => self.windows.get(&id.surface).is_some_and(|window| {
                window.id == *id
                    && self.window_visible_in_space(window, self.spaces.active(), output)
            }),
            SceneOwner::Layer(id) => self.layer(id).is_some_and(|layer| {
                layer.mapped
                    && layer.displayed_location().is_some()
                    && output.is_none_or(|identity| layer.output.as_ref() == Some(identity))
            }),
        }
    }

    pub(super) fn input_popup_id(&self, surface: &ObjectId) -> Option<InputPopupId> {
        let popup = self.input_method.popup.as_ref()?;
        (popup.native.wl_surface().id() == *surface && self.input_popup_origin(surface).is_some())
            .then(|| popup.id.clone())
    }

    /// Returns whether `root` still belongs to the same active input-popup
    /// session captured in `captured`, even if the client temporarily hid the
    /// persistent popup with `attach(nil)` before the frame callback fired.
    pub(super) fn input_popup_owns_frame(&self, root: &ObjectId, captured: &InputPopupId) -> bool {
        let Some(popup) = self.input_method.popup.as_ref() else {
            return false;
        };
        popup.id == *captured
            && popup.native.wl_surface().id() == *root
            && self.input_popup_session_live(popup)
    }

    /// Returns the active input popup when its session is live on `output` but
    /// the popup surface currently has no mapped buffer (for example after a
    /// fast `attach(nil)` hide or a pre-attach frame request), so pending frame
    /// callbacks queued on the surface are still paced and cannot deadlock.
    pub(super) fn active_unmapped_input_popup(
        &self,
        output: Option<&WeakOutput>,
    ) -> Option<(&WlSurface, InputPopupId)> {
        let popup = self.input_method.popup.as_ref()?;
        if !self.input_popup_session_live(popup) {
            return None;
        }
        if self
            .input_popup_origin(&popup.native.wl_surface().id())
            .is_some()
        {
            return None;
        }
        if !self.scene_owner_visible_on(&popup.owner, output) {
            return None;
        }
        Some((popup.native.wl_surface(), popup.id.clone()))
    }

    pub(super) fn window_input_popup_in_space(
        &self,
        space: SpaceId,
        output: Option<&WeakOutput>,
    ) -> Option<(&Window, &WlSurface, Point<f64, Logical>)> {
        let popup = self.input_method.popup.as_ref()?;
        let SceneOwner::Window(id) = &popup.owner else {
            return None;
        };
        let window = self.windows.get(&id.surface).filter(|window| {
            window.id == *id && self.window_visible_in_space(window, space, output)
        })?;
        let origin = self.input_popup_origin(&popup.native.wl_surface().id())?;
        Some((window, popup.native.wl_surface(), origin))
    }

    pub(super) fn input_popup_origin(&self, surface: &ObjectId) -> Option<Point<f64, Logical>> {
        let popup = self.input_method.popup.as_ref()?;
        if popup.native.wl_surface().id() != *surface || !self.input_popup_session_live(popup) {
            return None;
        }
        let parent = popup.native.get_parent()?;
        let transform = self.surface_transform(&parent.surface)?;
        let owner = self.surface_owner(&parent.surface)?;
        let bounds = self.scene_owner_output(&owner)?.configuration.bounds();
        let tree =
            smithay::desktop::utils::bbox_from_surface_tree(popup.native.wl_surface(), (0, 0));
        if tree.size.w <= 0 || tree.size.h <= 0 {
            return None;
        }
        let cursor = popup.native.text_input_rectangle();
        let top = transform.global(cursor.loc.to_f64());
        let bottom = transform.global(
            (
                f64::from(cursor.loc.x),
                f64::from(cursor.loc.y) + f64::from(cursor.size.h),
            )
                .into(),
        );
        let x = top.x.clamp(
            bounds.loc.x,
            (bounds.loc.x + bounds.size.w - f64::from(tree.size.w)).max(bounds.loc.x),
        );
        let mut y = bottom.y;
        if y + f64::from(tree.size.h) > bounds.loc.y + bounds.size.h {
            y = top.y - f64::from(tree.size.h);
        }
        y = y.clamp(
            bounds.loc.y,
            (bounds.loc.y + bounds.size.h - f64::from(tree.size.h)).max(bounds.loc.y),
        );
        Some(Point::from((x, y)) - tree.loc.to_f64())
    }

    pub(super) fn input_popup_for_owner(
        &self,
        owner: &ObjectId,
    ) -> Option<(&WlSurface, Point<f64, Logical>)> {
        let popup = self
            .input_method
            .popup
            .as_ref()
            .filter(|popup| popup.owner.surface() == owner)?;
        Some((
            popup.native.wl_surface(),
            self.input_popup_origin(&popup.native.wl_surface().id())?,
        ))
    }

    pub(super) fn input_popup_contains(&self, surface: &ObjectId) -> bool {
        let Some(mut root) = self.surfaces.get(surface).cloned() else {
            return false;
        };
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        self.input_popup_origin(&root.id()).is_some()
    }

    fn clear_input_popup(&mut self) {
        if let Some(popup) = self.input_method.popup.take() {
            self.input_method.pointer_dirty = true;
            self.clear_output_tree(&popup.native.wl_surface().id());
            self.output_update = true;
        }
    }

    pub(super) fn hide_input_popup(&mut self) {
        self.input_method.deferred_popup = None;
        self.input_method.reusable_session = None;
        self.clear_input_popup();
    }

    pub(super) fn retire_input_popup(&mut self, surface: &WlSurface) {
        let surface_id = surface.id();
        let matches_popup = self.input_method.popup.as_ref().is_some_and(|popup| {
            popup.native.wl_surface() == surface || popup.id.parent == surface_id
        });
        let matches_deferred = self
            .input_method
            .deferred_popup
            .as_ref()
            .is_some_and(|popup| {
                popup.wl_surface() == surface
                    || popup
                        .get_parent()
                        .is_some_and(|parent| parent.surface.id() == surface_id)
            });
        if matches_popup || matches_deferred {
            self.hide_input_popup();
        } else if self
            .input_method
            .reusable_session
            .as_ref()
            .is_some_and(|session| session.parent == surface_id)
        {
            self.input_method.reusable_session = None;
        }
    }

    fn attach_input_popup(&mut self, native: PopupSurface) {
        let Some(parent) = native.get_parent() else {
            return;
        };
        let Some((parent_role, owner)) = self.input_popup_role(&parent.surface) else {
            if native.alive() {
                self.input_method.deferred_popup = Some(native);
            }
            return;
        };
        let role = native.surface_role.id();
        let parent_id = parent.surface.id();
        let generation = match self.input_method.reusable_session.as_ref() {
            Some(reusable)
                if reusable.role == role
                    && reusable.parent == parent_id
                    && self.input_method.focus.as_ref() == Some(&parent_id) =>
            {
                reusable.generation
            }
            _ => {
                self.input_method.generation += 1;
                self.input_method.generation
            }
        };
        let id = InputPopupId {
            role,
            parent: parent_id,
            generation,
        };
        self.input_method.reusable_session = Some(id.clone());
        self.input_method.deferred_popup = None;
        self.input_method.popup = Some(InputPopup {
            id,
            native,
            parent_role,
            owner,
            sent_rectangle: None,
            origin: None,
        });
        self.output_update = true;
    }

    fn try_attach_deferred_input_popup(&mut self) {
        let Some(native) = self.input_method.deferred_popup.take() else {
            return;
        };
        if !native.alive() {
            return;
        }
        let Some(parent) = native.get_parent() else {
            return;
        };
        if self.input_method.focus.as_ref() != Some(&parent.surface.id()) {
            return;
        }
        self.attach_input_popup(native);
    }

    pub(super) fn refresh_input_popup(&mut self) {
        if self.input_method.popup.is_none() {
            self.try_attach_deferred_input_popup();
        }
        let Some(popup) = &self.input_method.popup else {
            return;
        };
        let surface = popup.native.wl_surface().clone();
        let origin = self.input_popup_origin(&surface.id());
        if popup.origin != origin {
            self.input_method.popup.as_mut().unwrap().origin = origin;
            self.input_method.pointer_dirty = true;
            self.output_update = true;
        }
        if let Some(location) = origin {
            let popup = self.input_method.popup.as_ref().unwrap();
            let parent = popup.native.get_parent().unwrap();
            let cursor = popup.native.text_input_rectangle();
            let transform = self.surface_transform(&parent.surface).unwrap();
            let rectangle = Rectangle::new(
                (transform.global(cursor.loc.to_f64()) - location).to_i32_round(),
                cursor.size.to_f64().upscale(transform.scale).to_i32_round(),
            );
            let popup = self.input_method.popup.as_mut().unwrap();
            if popup.sent_rectangle != Some(rectangle) {
                popup.native.surface_role.text_input_rectangle(
                    rectangle.loc.x,
                    rectangle.loc.y,
                    rectangle.size.w,
                    rectangle.size.h,
                );
                popup.sent_rectangle = Some(rectangle);
            }
        }
        self.refresh_output_tree(&surface);
    }

    pub(super) fn refresh_input_method(&mut self) {
        self.sync_input_method_grab();
        let has_instance = self.seat.input_method().has_instance();
        let replay_state = self.input_method.virtual_state
            || self
                .input_method
                .devices
                .values()
                .any(|device| !device.forwarded.is_empty());
        if (!has_instance && (self.input_method.had_instance || replay_state))
            || (replay_state && !self.input_method_grabbed())
        {
            self.prepare_input_focus_change();
            if !has_instance {
                self.hide_input_popup();
            }
        } else if self
            .input_method
            .popup
            .as_ref()
            .is_some_and(|popup| !popup.native.alive())
        {
            self.hide_input_popup();
        }
        self.input_method.had_instance = has_instance;
        self.refresh_input_popup();
    }
}

impl TextInputActivation for State {
    fn activated(
        &mut self,
        _: Option<(smithay::reexports::wayland_protocols::wp::text_input::zv3::server::zwp_text_input_v3::ContentHint, smithay::reexports::wayland_protocols::wp::text_input::zv3::server::zwp_text_input_v3::ContentPurpose)>,
    ) {
        self.deactivate_text_input_v1(false);
        self.keyboard_trigger = None;
        self.refresh_input_popup();
    }
    fn deactivated(&mut self) {
        self.prepare_input_focus_change();
        self.keyboard_trigger = None;
        self.hide_input_popup();
    }
}

impl InputMethodHandler for State {
    fn new_popup(&mut self, native: PopupSurface) {
        self.clear_input_popup();
        self.input_method.deferred_popup = None;
        self.attach_input_popup(native);
        self.refresh_input_popup();
    }

    fn dismiss_popup(&mut self, popup: PopupSurface) {
        let matches_surface = |current: &PopupSurface| {
            current.surface_role == popup.surface_role
                && current.get_parent().map(|parent| parent.surface.id())
                    == popup.get_parent().map(|parent| parent.surface.id())
        };
        if self
            .input_method
            .popup
            .as_ref()
            .is_some_and(|current| matches_surface(&current.native))
        {
            self.clear_input_popup();
        }
        if self
            .input_method
            .deferred_popup
            .as_ref()
            .is_some_and(matches_surface)
        {
            self.input_method.deferred_popup = None;
        }
    }

    fn popup_repositioned(&mut self, popup: PopupSurface) {
        let Some(parent_id) = popup.get_parent().map(|parent| parent.surface.id()) else {
            return;
        };
        if let Some(current) = &mut self.input_method.popup
            && current.native.surface_role == popup.surface_role
            && current.id.parent == parent_id
        {
            current.native = popup;
            self.refresh_input_popup();
            self.output_update = true;
        } else if let Some(deferred) = &mut self.input_method.deferred_popup
            && deferred.surface_role == popup.surface_role
            && deferred
                .get_parent()
                .is_some_and(|parent| parent.surface.id() == parent_id)
        {
            *deferred = popup;
            self.refresh_input_popup();
            self.output_update = true;
        }
    }

    fn parent_geometry(&self, parent: &WlSurface) -> Rectangle<i32, Logical> {
        // The callback can outlive an unmapped parent; an empty hint cannot
        // admit a candidate surface into the scene.
        self.surface_origin(parent).map_or_else(
            || Rectangle::from_size((0, 0).into()),
            |origin| {
                Rectangle::new(
                    origin.to_i32_round(),
                    smithay::desktop::utils::bbox_from_surface_tree(parent, (0, 0)).size,
                )
            },
        )
    }

    fn prepare_keyboard_grab(&mut self) {
        self.prepare_input_focus_change();
        self.release_forwarded_physical_keys();
    }

    fn keyboard_grab_released(&mut self) {
        let before = self.keyboard.modifier_state().serialized;
        self.prepare_input_focus_change();
        if self.keyboard.modifier_state().serialized == before {
            let keyboard = self.keyboard.clone();
            keyboard.advertise_modifier_state(self);
        }
    }

    fn external_text_input_focus(&self) -> Option<WlSurface> {
        self.text_input_v1_active_surface()
    }

    fn commit_without_text_input_v3(
        &mut self,
        commit: Option<String>,
        preedit: Option<(String, i32, i32)>,
        delete: Option<(u32, u32)>,
    ) {
        self.deliver_text_input_v1_commit(commit, preedit, delete);
    }

    fn input_method_destroyed(&mut self) {
        self.deactivate_text_input_v1(false);
        self.hide_input_popup();
    }
}
