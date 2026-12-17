use std::collections::HashMap;

use smithay::{
    input::Seat,
    reexports::{
        wayland_protocols::wp::text_input::{
            zv1::server::{
                zwp_text_input_manager_v1::{self as manager, ZwpTextInputManagerV1},
                zwp_text_input_v1::{self as v1, ZwpTextInputV1},
            },
            zv3::server::zwp_text_input_v3::{ChangeCause, ContentHint, ContentPurpose},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
            backend::{ClientId, GlobalId},
            protocol::wl_surface::WlSurface,
        },
    },
    utils::{Logical, Rectangle},
    wayland::{input_method::InputMethodSeat, text_input::TextInputSeat},
};

use super::{ClientState, InputActivity, ObjectId, State};

struct TextInputV1Entry {
    resource: ZwpTextInputV1,
    serial: u32,
    surrounding_text: Option<(String, u32, u32)>,
    content_type: Option<(ContentHint, ContentPurpose)>,
    cursor_rectangle: Option<Rectangle<i32, Logical>>,
    has_preedit: bool,
}

struct ActiveTextInputV1 {
    object_id: ObjectId,
    surface: WlSurface,
}

pub(super) struct TextInputV1State {
    _global: GlobalId,
    entries: HashMap<ObjectId, TextInputV1Entry>,
    active: Option<ActiveTextInputV1>,
}

impl TextInputV1State {
    pub(super) fn new(display: &DisplayHandle) -> Self {
        Self {
            _global: display.create_global::<State, ZwpTextInputManagerV1, _>(1, ()),
            entries: HashMap::new(),
            active: None,
        }
    }
}

fn map_v1_hint(hint: u32) -> ContentHint {
    let mut out = ContentHint::None;
    if hint & 0x1 != 0 {
        out |= ContentHint::Completion;
    }
    if hint & 0x2 != 0 {
        out |= ContentHint::Spellcheck;
    }
    if hint & 0x4 != 0 {
        out |= ContentHint::AutoCapitalization;
    }
    if hint & 0x8 != 0 {
        out |= ContentHint::Lowercase;
    }
    if hint & 0x10 != 0 {
        out |= ContentHint::Uppercase;
    }
    if hint & 0x20 != 0 {
        out |= ContentHint::Titlecase;
    }
    if hint & 0x40 != 0 {
        out |= ContentHint::HiddenText;
    }
    if hint & 0x80 != 0 {
        out |= ContentHint::SensitiveData;
    }
    if hint & 0x100 != 0 {
        out |= ContentHint::Latin;
    }
    if hint & 0x200 != 0 {
        out |= ContentHint::Multiline;
    }
    out
}

fn map_v1_purpose(purpose: WEnum<v1::ContentPurpose>) -> ContentPurpose {
    match purpose {
        WEnum::Value(v1::ContentPurpose::Normal) => ContentPurpose::Normal,
        WEnum::Value(v1::ContentPurpose::Alpha) => ContentPurpose::Alpha,
        WEnum::Value(v1::ContentPurpose::Digits) => ContentPurpose::Digits,
        WEnum::Value(v1::ContentPurpose::Number) => ContentPurpose::Number,
        WEnum::Value(v1::ContentPurpose::Phone) => ContentPurpose::Phone,
        WEnum::Value(v1::ContentPurpose::Url) => ContentPurpose::Url,
        WEnum::Value(v1::ContentPurpose::Email) => ContentPurpose::Email,
        WEnum::Value(v1::ContentPurpose::Name) => ContentPurpose::Name,
        WEnum::Value(v1::ContentPurpose::Password) => ContentPurpose::Password,
        WEnum::Value(v1::ContentPurpose::Date) => ContentPurpose::Date,
        WEnum::Value(v1::ContentPurpose::Time) => ContentPurpose::Time,
        WEnum::Value(v1::ContentPurpose::Datetime) => ContentPurpose::Datetime,
        WEnum::Value(v1::ContentPurpose::Terminal) => ContentPurpose::Terminal,
        _ => ContentPurpose::Normal,
    }
}

impl State {
    pub(super) fn text_input_v1_active_surface(&self) -> Option<WlSurface> {
        self.text_input_v1
            .active
            .as_ref()
            .filter(|active| active.surface.is_alive())
            .map(|active| active.surface.clone())
    }

    pub(super) fn text_input_v1_active_on(&self, surface_id: &ObjectId) -> bool {
        self.text_input_v1
            .active
            .as_ref()
            .is_some_and(|active| active.surface.is_alive() && active.surface.id() == *surface_id)
    }

    fn forward_text_input_v1_state(&mut self, object_id: &ObjectId) {
        let (surrounding, content_type, rect) = {
            let Some(entry) = self.text_input_v1.entries.get(object_id) else {
                return;
            };
            (
                entry.surrounding_text.clone(),
                entry.content_type,
                entry.cursor_rectangle,
            )
        };
        let im = self.seat.input_method().clone();
        if let Some((text, cursor, anchor)) = surrounding {
            im.set_external_surrounding_text(text, cursor, anchor);
            im.set_external_text_change_cause(ChangeCause::InputMethod);
        }
        if let Some((hint, purpose)) = content_type {
            im.set_external_content_type(hint, purpose);
        }
        if let Some(rect) = rect {
            im.set_external_cursor_rectangle(self, rect);
        }
        im.commit_external_state();
    }

    /// Leaves the currently active `zwp_text_input_v1` object. When `deactivate_im`
    /// is true, also deactivates `zwp_input_method_v2` and cleans up grabs/popups.
    pub(super) fn deactivate_text_input_v1(&mut self, deactivate_im: bool) {
        let Some(active) = self.text_input_v1.active.take() else {
            return;
        };
        if let Some(entry) = self.text_input_v1.entries.get_mut(&active.object_id) {
            entry.has_preedit = false;
            if entry.resource.is_alive() {
                entry.resource.leave();
            }
        }
        if deactivate_im {
            let im = self.seat.input_method().clone();
            im.deactivate_external(self);
            self.prepare_input_focus_change();
            self.keyboard_trigger = None;
            self.hide_input_popup();
        }
    }

    pub(super) fn text_input_v1_focus_changed(&mut self, focused: Option<&WlSurface>) {
        let keep = self.text_input_v1.active.as_ref().is_some_and(|active| {
            !self.session_lock.active()
                && self.input_activity == InputActivity::Enabled
                && focused.is_some_and(|surface| surface.id() == active.surface.id())
        });
        if !keep && self.text_input_v1.active.is_some() {
            self.deactivate_text_input_v1(true);
        }
    }

    pub(super) fn retire_text_input_v1_surface(&mut self, surface_id: &ObjectId) {
        if self
            .text_input_v1
            .active
            .as_ref()
            .is_some_and(|active| active.surface.id() == *surface_id)
        {
            self.deactivate_text_input_v1(true);
        }
    }

    pub(super) fn deliver_text_input_v1_commit(
        &mut self,
        commit: Option<String>,
        preedit: Option<(String, i32, i32)>,
        delete: Option<(u32, u32)>,
    ) {
        let Some(active_id) = self
            .text_input_v1
            .active
            .as_ref()
            .filter(|active| active.surface.is_alive())
            .map(|active| active.object_id.clone())
        else {
            return;
        };
        let Some(entry) = self.text_input_v1.entries.get_mut(&active_id) else {
            return;
        };
        if !entry.resource.is_alive() {
            return;
        }
        let serial = entry.serial;
        let had_commit = commit.is_some() || delete.is_some();
        if let Some((before, after)) = delete {
            let index = -i32::try_from(before).unwrap_or(i32::MAX);
            let length = before.saturating_add(after);
            entry.resource.delete_surrounding_text(index, length);
        }
        if had_commit {
            entry
                .resource
                .commit_string(serial, commit.unwrap_or_default());
            entry.has_preedit = false;
        }
        if let Some((text, cursor_begin, cursor_end)) = preedit {
            if !text.is_empty() {
                entry.resource.preedit_styling(
                    0,
                    text.len() as u32,
                    v1::PreeditStyle::Underline,
                );
                if cursor_begin >= 0 && cursor_end > cursor_begin {
                    let begin = (cursor_begin as usize).min(text.len());
                    let end = (cursor_end as usize).min(text.len());
                    if end > begin {
                        entry.resource.preedit_styling(
                            begin as u32,
                            (end - begin) as u32,
                            v1::PreeditStyle::Highlight,
                        );
                    }
                }
                let cursor = if cursor_begin < 0 {
                    -1
                } else {
                    (cursor_begin as usize)
                        .min(text.len())
                        .min(i32::MAX as usize) as i32
                };
                entry.resource.preedit_cursor(cursor);
                entry.resource.preedit_string(serial, text, String::new());
                entry.has_preedit = true;
            } else if entry.has_preedit || !had_commit {
                entry.resource.preedit_cursor(0);
                entry
                    .resource
                    .preedit_string(serial, String::new(), String::new());
                entry.has_preedit = false;
            }
        } else if entry.has_preedit && !had_commit {
            entry.resource.preedit_cursor(0);
            entry
                .resource
                .preedit_string(serial, String::new(), String::new());
            entry.has_preedit = false;
        }
    }
}

impl GlobalDispatch<ZwpTextInputManagerV1, ()> for State {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<ZwpTextInputManagerV1>,
        _: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _: &()) -> bool {
        ClientState::is_desktop(&client)
    }
}

impl Dispatch<ZwpTextInputManagerV1, ()> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &ZwpTextInputManagerV1,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let manager::Request::CreateTextInput { id } = request {
            let resource = data_init.init(id, ());
            state.text_input_v1.entries.insert(
                resource.id(),
                TextInputV1Entry {
                    resource,
                    serial: 0,
                    surrounding_text: None,
                    content_type: None,
                    cursor_rectangle: None,
                    has_preedit: false,
                },
            );
        }
    }
}

impl Dispatch<ZwpTextInputV1, ()> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        resource: &ZwpTextInputV1,
        request: v1::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let id = resource.id();
        match request {
            v1::Request::Activate { seat, surface } => {
                let seat_ok = Seat::<State>::from_resource(&seat).as_ref() == Some(&state.seat);
                let focused = state
                    .keyboard
                    .current_focus()
                    .is_some_and(|focused| focused.id() == surface.id());
                let same_client = id.same_client_as(&surface.id());
                let im_available = state.seat.input_method().has_instance();
                let v3_active = state.seat.text_input().has_active_text_input();
                if !seat_ok
                    || !focused
                    || !same_client
                    || !im_available
                    || v3_active
                    || state.session_lock.active()
                    || state.input_activity != InputActivity::Enabled
                {
                    return;
                }
                if state
                    .text_input_v1
                    .active
                    .as_ref()
                    .is_some_and(|active| active.object_id == id && active.surface.id() == surface.id())
                {
                    return;
                }
                if state.text_input_v1.active.is_some() {
                    state.deactivate_text_input_v1(true);
                }
                state.text_input_v1.active = Some(ActiveTextInputV1 {
                    object_id: id.clone(),
                    surface: surface.clone(),
                });
                if let Some(entry) = state.text_input_v1.entries.get_mut(&id) {
                    entry.has_preedit = false;
                }
                resource.enter(&surface);
                let im = state.seat.input_method().clone();
                im.activate_external(state, &surface);
                state.forward_text_input_v1_state(&id);
                state.keyboard_trigger = None;
                state.refresh_input_popup();
            }
            v1::Request::Deactivate { seat } => {
                if Seat::<State>::from_resource(&seat).as_ref() != Some(&state.seat) {
                    return;
                }
                if state
                    .text_input_v1
                    .active
                    .as_ref()
                    .is_some_and(|active| active.object_id == id)
                {
                    state.deactivate_text_input_v1(true);
                }
            }
            v1::Request::Reset => {
                let Some(surface) = state
                    .text_input_v1
                    .active
                    .as_ref()
                    .filter(|active| active.object_id == id && active.surface.is_alive())
                    .map(|active| active.surface.clone())
                else {
                    return;
                };
                if let Some(entry) = state.text_input_v1.entries.get_mut(&id) {
                    entry.has_preedit = false;
                }
                let im = state.seat.input_method().clone();
                im.deactivate_external(state);
                im.activate_external(state, &surface);
                state.forward_text_input_v1_state(&id);
                state.refresh_input_popup();
            }
            v1::Request::SetSurroundingText {
                text,
                cursor,
                anchor,
            } => {
                if text.len() > 4000
                    || (cursor as usize) > text.len()
                    || (anchor as usize) > text.len()
                    || !text.is_char_boundary(cursor as usize)
                    || !text.is_char_boundary(anchor as usize)
                {
                    return;
                }
                if let Some(entry) = state.text_input_v1.entries.get_mut(&id) {
                    entry.surrounding_text = Some((text, cursor, anchor));
                }
            }
            v1::Request::SetContentType { hint, purpose } => {
                let hint = map_v1_hint(u32::from(hint));
                let purpose = map_v1_purpose(purpose);
                if let Some(entry) = state.text_input_v1.entries.get_mut(&id) {
                    entry.content_type = Some((hint, purpose));
                }
            }
            v1::Request::SetCursorRectangle {
                x,
                y,
                width,
                height,
            } => {
                let rect = Rectangle::new((x, y).into(), (width.max(0), height.max(0)).into());
                if let Some(entry) = state.text_input_v1.entries.get_mut(&id) {
                    entry.cursor_rectangle = Some(rect);
                }
                if state
                    .text_input_v1
                    .active
                    .as_ref()
                    .is_some_and(|active| active.object_id == id)
                {
                    let im = state.seat.input_method().clone();
                    im.set_external_cursor_rectangle(state, rect);
                }
            }
            v1::Request::CommitState { serial } => {
                if let Some(entry) = state.text_input_v1.entries.get_mut(&id) {
                    entry.serial = serial;
                }
                if state
                    .text_input_v1
                    .active
                    .as_ref()
                    .is_some_and(|active| active.object_id == id)
                {
                    state.forward_text_input_v1_state(&id);
                }
            }
            v1::Request::ShowInputPanel
            | v1::Request::HideInputPanel
            | v1::Request::SetPreferredLanguage { .. }
            | v1::Request::InvokeAction { .. } => {}
            _ => {}
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, resource: &ZwpTextInputV1, _: &()) {
        let id = resource.id();
        let was_active = state
            .text_input_v1
            .active
            .as_ref()
            .is_some_and(|active| active.object_id == id);
        state.text_input_v1.entries.remove(&id);
        if was_active {
            state.deactivate_text_input_v1(true);
        }
    }
}
