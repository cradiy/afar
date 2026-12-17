use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU32, Ordering},
};

use wayland_client::protocol::wl_registry;
use wayland_protocols::wp::text_input::{
    zv1::client::{
        zwp_text_input_manager_v1::ZwpTextInputManagerV1,
        zwp_text_input_v1::{self as v1, ZwpTextInputV1},
    },
    zv3::client::{
        zwp_text_input_manager_v3::ZwpTextInputManagerV3,
        zwp_text_input_v3::{self as v3, ZwpTextInputV3},
    },
};
use wayland_protocols_misc::zwp_input_method_v2::client::{
    zwp_input_method_manager_v2::ZwpInputMethodManagerV2,
    zwp_input_method_v2::{self as im, ZwpInputMethodV2},
    zwp_input_popup_surface_v2::{self as im_popup, ZwpInputPopupSurfaceV2},
};

use super::*;

#[derive(Default)]
struct TextV1Registry {
    text_v1: Option<ZwpTextInputManagerV1>,
    text_v3: Option<ZwpTextInputManagerV3>,
    im_manager: Option<ZwpInputMethodManagerV2>,
}

struct V3Sink;

impl Dispatch<ZwpTextInputV3, V3Sink> for Probe {
    fn event(
        _: &mut Self,
        _: &ZwpTextInputV3,
        _: v3::Event,
        _: &V3Sink,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

type SharedTextV1Registry = Arc<Mutex<TextV1Registry>>;

#[derive(Debug, PartialEq, Eq)]
enum TextV1Event {
    Enter(u32),
    Leave,
    PreeditStyling(u32, u32, u32),
    PreeditCursor(i32),
    PreeditString(u32, String, String),
    DeleteSurrounding(i32, u32),
    CommitString(u32, String),
}

type SharedTextV1Log = Arc<Mutex<Vec<TextV1Event>>>;

#[derive(Debug, PartialEq, Eq)]
enum ImEvent {
    Activate,
    Deactivate,
    Surrounding(String, u32, u32),
    ContentType(u32, u32),
    Done,
    PopupRect(i32, i32, i32, i32),
}

#[derive(Default)]
struct ImBridgeLog {
    events: Mutex<Vec<ImEvent>>,
    serial: AtomicU32,
}

type SharedImLog = Arc<ImBridgeLog>;

delegate_noop!(Probe: ZwpTextInputManagerV1);

impl Dispatch<wl_registry::WlRegistry, SharedTextV1Registry> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        data: &SharedTextV1Registry,
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            let mut reg = data.lock().unwrap();
            match interface.as_str() {
                "zwp_text_input_manager_v1" => {
                    assert_eq!(version, 1);
                    reg.text_v1 = Some(registry.bind(name, 1, queue, ()));
                }
                "zwp_text_input_manager_v3" => {
                    reg.text_v3 = Some(registry.bind(name, 1, queue, ()));
                }
                "zwp_input_method_manager_v2" => {
                    reg.im_manager = Some(registry.bind(name, 1, queue, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<ZwpTextInputV1, SharedTextV1Log> for Probe {
    fn event(
        _: &mut Self,
        _: &ZwpTextInputV1,
        event: v1::Event,
        log: &SharedTextV1Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut events = log.lock().unwrap();
        match event {
            v1::Event::Enter { surface } => {
                events.push(TextV1Event::Enter(surface.id().protocol_id()));
            }
            v1::Event::Leave => {
                events.push(TextV1Event::Leave);
            }
            v1::Event::PreeditStyling {
                index,
                length,
                style,
            } => {
                events.push(TextV1Event::PreeditStyling(index, length, u32::from(style)));
            }
            v1::Event::PreeditCursor { index } => {
                events.push(TextV1Event::PreeditCursor(index));
            }
            v1::Event::PreeditString {
                serial,
                text,
                commit,
            } => {
                events.push(TextV1Event::PreeditString(serial, text, commit));
            }
            v1::Event::DeleteSurroundingText { index, length } => {
                events.push(TextV1Event::DeleteSurrounding(index, length));
            }
            v1::Event::CommitString { serial, text } => {
                events.push(TextV1Event::CommitString(serial, text));
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpInputMethodV2, SharedImLog> for Probe {
    fn event(
        _: &mut Self,
        _: &ZwpInputMethodV2,
        event: im::Event,
        log: &SharedImLog,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            im::Event::Activate => log.events.lock().unwrap().push(ImEvent::Activate),
            im::Event::Deactivate => log.events.lock().unwrap().push(ImEvent::Deactivate),
            im::Event::SurroundingText {
                text,
                cursor,
                anchor,
            } => {
                log.events
                    .lock()
                    .unwrap()
                    .push(ImEvent::Surrounding(text, cursor, anchor));
            }
            im::Event::ContentType { hint, purpose } => {
                log.events
                    .lock()
                    .unwrap()
                    .push(ImEvent::ContentType(u32::from(hint), u32::from(purpose)));
            }
            im::Event::Done => {
                log.serial.fetch_add(1, Ordering::Relaxed);
                log.events.lock().unwrap().push(ImEvent::Done);
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpInputPopupSurfaceV2, SharedImLog> for Probe {
    fn event(
        _: &mut Self,
        _: &ZwpInputPopupSurfaceV2,
        event: im_popup::Event,
        log: &SharedImLog,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let im_popup::Event::TextInputRectangle {
            x,
            y,
            width,
            height,
        } = event
        {
            log.events
                .lock()
                .unwrap()
                .push(ImEvent::PopupRect(x, y, width, height));
        }
    }
}

fn bind_v1_registry(client: &mut TestClient, server: &mut WaylandServer) -> SharedTextV1Registry {
    let reg = SharedTextV1Registry::default();
    let _registry = client
        .connection
        .display()
        .get_registry(&client.queue.handle(), reg.clone());
    client.sync(server);
    reg
}

fn place_floating(server: &mut WaylandServer, id: &WindowId, loc: (i32, i32), size: (i32, i32)) {
    let target = server.window(id).unwrap().mapping().unwrap();
    server
        .arrange_windows(|_| {
            vec![WindowPlacement::Floating {
                target,
                location: loc.into(),
                size: Some(size.into()),
            }]
        })
        .unwrap();
}

#[test]
fn text_input_v1_bridges_activation_surrounding_preedit_commit_delete_and_popup_rectangle() {
    let mut server = WaylandServer::new().unwrap();
    mode::output(&mut server, (200, 120), 1., (0, 0));

    // Mock IME client binds zwp_input_method_v2 and creates a candidate popup surface.
    let mut ime = TestClient::connect(&mut server);
    let ime_reg = bind_v1_registry(&mut ime, &mut server);
    let im_mgr = ime_reg.lock().unwrap().im_manager.clone().unwrap();
    let im_log = SharedImLog::default();
    let im_obj = im_mgr.get_input_method(
        ime.probe.seat.as_ref().unwrap(),
        &ime.queue.handle(),
        im_log.clone(),
    );
    let popup_surface = ime
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&ime.queue.handle(), ());
    let popup_buf = ime.buffer(30, 16, wl_shm::Format::Argb8888);
    let _im_popup = im_obj.get_input_popup_surface(
        &popup_surface,
        &ime.queue.handle(),
        im_log.clone(),
    );
    popup_surface.attach(Some(&popup_buf.proxy), 0, 0);
    popup_surface.commit();
    ime.sync(&mut server);

    // Legacy v1 client maps a focused window and an unfocused background window.
    let mut app = TestClient::connect(&mut server);
    let app_reg = bind_v1_registry(&mut app, &mut server);
    let v1_mgr = app_reg.lock().unwrap().text_v1.clone().unwrap();
    let buf = app.buffer(80, 60, wl_shm::Format::Xrgb8888);
    let win = Native::new(&app);
    win.map(&mut app, &mut server, &buf);
    let win_id = win.id(&server, &app);
    place_floating(&mut server, &win_id, (20, 15), (80, 60));

    let other = Native::new(&app);
    other.map(&mut app, &mut server, &buf);
    let other_id = other.id(&server, &app);
    place_floating(&mut server, &other_id, (110, 15), (80, 60));

    assert!(server.activate_window(&win_id));
    app.sync(&mut server);
    ime.sync(&mut server);
    im_log.events.lock().unwrap().clear();

    // Unfocused surface cannot activate text_input_v1.
    let ignored_log = SharedTextV1Log::default();
    let ignored = v1_mgr.create_text_input(&app.queue.handle(), ignored_log.clone());
    ignored.activate(app.probe.seat.as_ref().unwrap(), &other.surface);
    app.sync(&mut server);
    ime.sync(&mut server);
    assert!(ignored_log.lock().unwrap().is_empty());
    assert!(im_log.events.lock().unwrap().is_empty());

    // Focused surface activates text_input_v1, sends surrounding text, content type, cursor rect, and commit_state.
    let v1_log = SharedTextV1Log::default();
    let ti = v1_mgr.create_text_input(&app.queue.handle(), v1_log.clone());
    ti.set_surrounding_text("hello".into(), 5, 5);
    ti.set_content_type(v1::ContentHint::Lowercase, v1::ContentPurpose::Email);
    ti.set_cursor_rectangle(10, 12, 2, 16);
    ti.activate(app.probe.seat.as_ref().unwrap(), &win.surface);
    ti.commit_state(7);
    app.sync(&mut server);
    ime.sync(&mut server);

    assert_eq!(
        *v1_log.lock().unwrap(),
        [TextV1Event::Enter(win.surface.id().protocol_id())]
    );
    {
        let events = im_log.events.lock().unwrap();
        assert!(events.contains(&ImEvent::Activate));
        assert!(events.contains(&ImEvent::Surrounding("hello".into(), 5, 5)));
        assert!(events.contains(&ImEvent::ContentType(0x8, 6)));
        assert!(events.contains(&ImEvent::Done));
        assert!(
            events.iter().any(|ev| matches!(ev, ImEvent::PopupRect(_, _, 2, 16))),
            "IME popup surface must receive cursor rectangle from text_input_v1: {events:?}"
        );
    }

    // IME composes preedit string and commits -> v1 receives styling, cursor, and preedit_string with serial 7.
    v1_log.lock().unwrap().clear();
    let serial = im_log.serial.load(Ordering::Relaxed);
    im_obj.set_preedit_string("nihao".into(), 2, 5);
    im_obj.commit(serial);
    ime.sync(&mut server);
    app.sync(&mut server);
    assert_eq!(
        *v1_log.lock().unwrap(),
        [
            TextV1Event::PreeditStyling(0, 5, v1::PreeditStyle::Underline as u32),
            TextV1Event::PreeditStyling(2, 3, v1::PreeditStyle::Highlight as u32),
            TextV1Event::PreeditCursor(2),
            TextV1Event::PreeditString(7, "nihao".into(), "".into()),
        ]
    );

    // IME deletes surrounding text and commits final text -> v1 receives delete_surrounding_text then commit_string.
    v1_log.lock().unwrap().clear();
    let serial = im_log.serial.load(Ordering::Relaxed);
    im_obj.delete_surrounding_text(2, 1);
    im_obj.commit_string("你好".into());
    im_obj.commit(serial);
    ime.sync(&mut server);
    app.sync(&mut server);
    assert_eq!(
        *v1_log.lock().unwrap(),
        [
            TextV1Event::DeleteSurrounding(-2, 3),
            TextV1Event::CommitString(7, "你好".into()),
        ]
    );

    // Switching keyboard focus away sends leave and deactivates IME cleanly.
    v1_log.lock().unwrap().clear();
    im_log.events.lock().unwrap().clear();
    assert!(server.activate_window(&other_id));
    app.sync(&mut server);
    ime.sync(&mut server);
    assert_eq!(*v1_log.lock().unwrap(), [TextV1Event::Leave]);
    assert!(im_log.events.lock().unwrap().contains(&ImEvent::Deactivate));
}

#[test]
fn text_input_v1_handles_reset_deactivate_v3_preemption_and_ime_disconnect() {
    let mut server = WaylandServer::new().unwrap();
    mode::output(&mut server, (200, 120), 1., (0, 0));

    let mut ime = TestClient::connect(&mut server);
    let ime_reg = bind_v1_registry(&mut ime, &mut server);
    let im_mgr = ime_reg.lock().unwrap().im_manager.clone().unwrap();
    let im_log = SharedImLog::default();
    let im_obj = im_mgr.get_input_method(
        ime.probe.seat.as_ref().unwrap(),
        &ime.queue.handle(),
        im_log.clone(),
    );
    ime.sync(&mut server);

    let mut app = TestClient::connect(&mut server);
    let app_reg = bind_v1_registry(&mut app, &mut server);
    let v1_mgr = app_reg.lock().unwrap().text_v1.clone().unwrap();
    let v3_mgr = app_reg.lock().unwrap().text_v3.clone().unwrap();
    let buf = app.buffer(80, 60, wl_shm::Format::Xrgb8888);
    let win = Native::new(&app);
    win.map(&mut app, &mut server, &buf);
    let win_id = win.id(&server, &app);
    place_floating(&mut server, &win_id, (20, 15), (80, 60));
    assert!(server.activate_window(&win_id));
    app.sync(&mut server);
    ime.sync(&mut server);

    // Activate v1, then reset -> IME receives deactivate + activate + re-forwarded state, v1 stays active.
    let v1_log = SharedTextV1Log::default();
    let ti = v1_mgr.create_text_input(&app.queue.handle(), v1_log.clone());
    ti.set_surrounding_text("abc".into(), 3, 3);
    ti.activate(app.probe.seat.as_ref().unwrap(), &win.surface);
    ti.commit_state(1);
    app.sync(&mut server);
    ime.sync(&mut server);
    v1_log.lock().unwrap().clear();
    im_log.events.lock().unwrap().clear();

    ti.reset();
    app.sync(&mut server);
    ime.sync(&mut server);
    assert!(v1_log.lock().unwrap().is_empty());
    {
        let events = im_log.events.lock().unwrap();
        let deactivate_pos = events
            .iter()
            .position(|ev| *ev == ImEvent::Deactivate)
            .expect("reset must deactivate IME first");
        let activate_pos = events
            .iter()
            .position(|ev| *ev == ImEvent::Activate)
            .expect("reset must re-activate IME");
        assert!(deactivate_pos < activate_pos);
        assert!(events.contains(&ImEvent::Surrounding("abc".into(), 3, 3)));
    }

    // Explicit deactivate sends leave and deactivates IME.
    im_log.events.lock().unwrap().clear();
    ti.deactivate(app.probe.seat.as_ref().unwrap());
    app.sync(&mut server);
    ime.sync(&mut server);
    assert_eq!(*v1_log.lock().unwrap(), [TextV1Event::Leave]);
    assert!(im_log.events.lock().unwrap().contains(&ImEvent::Deactivate));

    // Re-activate v1, then enable v3 on the same focused surface -> v3 preempts v1 cleanly.
    v1_log.lock().unwrap().clear();
    ti.activate(app.probe.seat.as_ref().unwrap(), &win.surface);
    app.sync(&mut server);
    assert_eq!(
        *v1_log.lock().unwrap(),
        [TextV1Event::Enter(win.surface.id().protocol_id())]
    );
    v1_log.lock().unwrap().clear();

    let v3 = v3_mgr.get_text_input(
        app.probe.seat.as_ref().unwrap(),
        &app.queue.handle(),
        V3Sink,
    );
    app.sync(&mut server);
    v3.enable();
    v3.commit();
    app.sync(&mut server);
    ime.sync(&mut server);
    assert_eq!(*v1_log.lock().unwrap(), [TextV1Event::Leave]);

    // While v3 is active, v1 activate is ignored.
    v1_log.lock().unwrap().clear();
    ti.activate(app.probe.seat.as_ref().unwrap(), &win.surface);
    app.sync(&mut server);
    assert!(v1_log.lock().unwrap().is_empty());

    // Disabling v3 allows v1 to activate again, and destroying the IME cleanly leaves v1.
    v3.disable();
    v3.commit();
    app.sync(&mut server);
    ime.sync(&mut server);

    ti.activate(app.probe.seat.as_ref().unwrap(), &win.surface);
    app.sync(&mut server);
    assert_eq!(
        *v1_log.lock().unwrap(),
        [TextV1Event::Enter(win.surface.id().protocol_id())]
    );
    v1_log.lock().unwrap().clear();

    im_obj.destroy();
    ime.sync(&mut server);
    app.sync(&mut server);
    assert_eq!(*v1_log.lock().unwrap(), [TextV1Event::Leave]);
}
