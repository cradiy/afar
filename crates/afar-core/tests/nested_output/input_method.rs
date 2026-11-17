use std::net::Shutdown;
use wayland_client::Proxy;
use wayland_protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3, zwp_text_input_v3,
};
use wayland_protocols_misc::zwp_input_method_v2::client::{
    zwp_input_method_manager_v2, zwp_input_method_v2, zwp_input_popup_surface_v2,
};

use super::*;

#[derive(Default)]
pub(super) struct ImeProbe {
    pub text_manager: Option<zwp_text_input_manager_v3::ZwpTextInputManagerV3>,
    pub method_manager: Option<zwp_input_method_manager_v2::ZwpInputMethodManagerV2>,
    serial: u32,
    entered: bool,
    preedit: Option<String>,
    commit: Option<String>,
    rectangle: Option<(i32, i32, i32, i32)>,
}
delegate_noop!(Probe: zwp_text_input_manager_v3::ZwpTextInputManagerV3);
delegate_noop!(Probe: zwp_input_method_manager_v2::ZwpInputMethodManagerV2);
impl Dispatch<zwp_text_input_v3::ZwpTextInputV3, ()> for Probe {
    fn event(
        probe: &mut Self,
        _: &zwp_text_input_v3::ZwpTextInputV3,
        event: zwp_text_input_v3::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let state = &mut probe.input_method;
        match event {
            zwp_text_input_v3::Event::Enter { .. } => state.entered = true,
            zwp_text_input_v3::Event::Leave { .. } => state.entered = false,
            zwp_text_input_v3::Event::PreeditString { text, .. } => state.preedit = text,
            zwp_text_input_v3::Event::CommitString { text } => state.commit = text,
            zwp_text_input_v3::Event::DeleteSurroundingText { .. }
            | zwp_text_input_v3::Event::Done { .. } => (),
            _ => panic!("unexpected text-input event"),
        }
    }
}
impl Dispatch<zwp_input_method_v2::ZwpInputMethodV2, ()> for Probe {
    fn event(
        probe: &mut Self,
        _: &zwp_input_method_v2::ZwpInputMethodV2,
        event: zwp_input_method_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_input_method_v2::Event::Done => {
                probe.input_method.serial = probe.input_method.serial.wrapping_add(1)
            }
            zwp_input_method_v2::Event::Activate
            | zwp_input_method_v2::Event::Deactivate
            | zwp_input_method_v2::Event::SurroundingText { .. }
            | zwp_input_method_v2::Event::ContentType { .. }
            | zwp_input_method_v2::Event::TextChangeCause { .. } => (),
            _ => panic!("unexpected input-method event"),
        }
    }
}
impl Dispatch<zwp_input_popup_surface_v2::ZwpInputPopupSurfaceV2, ()> for Probe {
    fn event(
        probe: &mut Self,
        _: &zwp_input_popup_surface_v2::ZwpInputPopupSurfaceV2,
        event: zwp_input_popup_surface_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_input_popup_surface_v2::Event::TextInputRectangle {
            x,
            y,
            width,
            height,
        } = event
        {
            probe.input_method.rectangle = Some((x, y, width, height));
        }
    }
}
fn sync(loop_: &mut EventLoop<Runtime>, runtime: &mut Runtime, client: &mut Client) {
    client.sync_with(|| loop_.dispatch(Duration::from_millis(20), runtime).unwrap());
}
pub(super) fn bitmap(client: &Client, size: (i32, i32), color: u32) -> wl_buffer::WlBuffer {
    let file = File::from(memfd_create(c"afar-ime-native", MemfdFlags::CLOEXEC).unwrap());
    let bytes = color.to_ne_bytes().repeat((size.0 * size.1) as usize);
    file.set_len(bytes.len() as u64).unwrap();
    file.write_all_at(&bytes, 0).unwrap();
    let pool = client.probe.shm.as_ref().unwrap().create_pool(
        file.as_fd(),
        bytes.len() as i32,
        &client.queue.handle(),
        (),
    );
    let buffer = pool.create_buffer(
        0,
        size.0,
        size.1,
        size.0 * 4,
        wl_shm::Format::Xrgb8888,
        &client.queue.handle(),
        Arc::new(AtomicUsize::new(0)),
    );
    pool.destroy();
    buffer
}
struct App {
    client: Client,
    surface: wl_surface::WlSurface,
    xdg: xdg_surface::XdgSurface,
    top: xdg_toplevel::XdgToplevel,
    text: zwp_text_input_v3::ZwpTextInputV3,
    buffer: wl_buffer::WlBuffer,
    owner: afar_core::wayland::WindowId,
}
impl App {
    fn new(
        loop_: &mut EventLoop<Runtime>,
        runtime: &mut Runtime,
        dispatcher: &Dispatcher<'static, WaylandSource, Runtime>,
        location: (i32, i32),
    ) -> Self {
        let mut client = Client::connect(dispatcher.as_source_mut().server_mut());
        let surface = client
            .probe
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&client.queue.handle(), ());
        let xdg = client.probe.xdg.as_ref().unwrap().get_xdg_surface(
            &surface,
            &client.queue.handle(),
            (),
        );
        let top = xdg.get_toplevel(&client.queue.handle(), ());
        surface.commit();
        sync(loop_, runtime, &mut client);
        xdg.ack_configure(*client.probe.configures.last().unwrap());
        let buffer = bitmap(&client, (12, 8), 0xff123456);
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, 12, 8);
        surface.commit();
        sync(loop_, runtime, &mut client);
        let owner = {
            let source = dispatcher.as_source_ref();
            let server = source.server();
            server
                .windows()
                .find(|window| {
                    server
                        .surface(window.surface_id())
                        .unwrap()
                        .client()
                        .unwrap()
                        .id()
                        == client.server_id
                })
                .unwrap()
                .id()
                .clone()
        };
        dispatcher
            .as_source_mut()
            .server_mut()
            .place_window(&owner, location.into());
        let text = client
            .probe
            .input_method
            .text_manager
            .as_ref()
            .unwrap()
            .get_text_input(
                client.probe.keyboard.seat.as_ref().unwrap(),
                &client.queue.handle(),
                (),
            );
        sync(loop_, runtime, &mut client);
        Self {
            client,
            surface,
            xdg,
            top,
            text,
            buffer,
            owner,
        }
    }
    fn enable(
        &mut self,
        loop_: &mut EventLoop<Runtime>,
        runtime: &mut Runtime,
        dispatcher: &Dispatcher<'static, WaylandSource, Runtime>,
    ) {
        dispatcher
            .as_source_mut()
            .server_mut()
            .set_keyboard_focus(Some(&self.owner));
        sync(loop_, runtime, &mut self.client);
        assert!(self.client.probe.input_method.entered);
        self.text.enable();
        self.text.set_cursor_rectangle(3, 4, 2, 2);
        self.text.commit();
        sync(loop_, runtime, &mut self.client);
    }
}
pub(super) fn check(
    loop_: &mut EventLoop<Runtime>,
    runtime: &mut Runtime,
    dispatcher: &Dispatcher<'static, WaylandSource, Runtime>,
    restore: &afar_core::wayland::WindowId,
) {
    let configuration = dispatcher
        .as_source_ref()
        .server()
        .output_configuration()
        .unwrap();
    let height = (f64::from(configuration.size.h) / configuration.scale).round() as i32;
    let mut ime = Client::connect(dispatcher.as_source_mut().server_mut());
    let method = ime
        .probe
        .input_method
        .method_manager
        .as_ref()
        .unwrap()
        .get_input_method(
            ime.probe.keyboard.seat.as_ref().unwrap(),
            &ime.queue.handle(),
            (),
        );
    let surface = ime
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&ime.queue.handle(), ());
    let role = method.get_input_popup_surface(&surface, &ime.queue.handle(), ());
    let view = scaling::viewport(&ime, &surface, (10, 3));
    let fractional = scaling::fractional(&ime, &surface);
    let green = bitmap(&ime, (20, 6), 0xff00ff00);
    surface.attach(Some(&green), 0, 0);
    surface.damage_buffer(0, 0, 20, 6);
    surface.commit();
    sync(loop_, runtime, &mut ime);
    let sid = {
        let source = dispatcher.as_source_ref();
        source
            .server()
            .surfaces()
            .find(|candidate| {
                candidate.client().unwrap().id() == ime.server_id
                    && candidate.id().protocol_id() == surface.id().protocol_id()
            })
            .unwrap()
            .id()
    };
    let mut first = App::new(loop_, runtime, dispatcher, (1, height - 8));
    first.enable(loop_, runtime, dispatcher);
    sync(loop_, runtime, &mut ime);
    assert_eq!(ime.probe.input_method.rectangle, Some((0, 3, 2, 2)));
    method.set_preedit_string("ni".into(), 2, 2);
    method.commit_string("你".into());
    method.commit(ime.probe.input_method.serial);
    sync(loop_, runtime, &mut ime);
    sync(loop_, runtime, &mut first.client);
    assert_eq!(
        first.client.probe.input_method.preedit.as_deref(),
        Some("ni")
    );
    assert_eq!(
        first.client.probe.input_method.commit.as_deref(),
        Some("你")
    );
    assert_eq!(
        first.client.probe.keyboard.surface.as_ref(),
        Some(&first.surface.id())
    );
    dispatcher
        .as_source_mut()
        .server_mut()
        .set_appearance(afar_core::wayland::Appearance {
            corner_radius: 12,
            focus_width: 3,
            focus_color: [196. / 255., 155. / 255., 1., 1.],
        });
    let pixels = dispatcher
        .as_source_ref()
        .server()
        .scene_render_elements(
            runtime.output.renderer(),
            None,
            (4, height - 7).into(),
            1.0.into(),
        )
        .unwrap();
    check_gpu_pixels(runtime.output.renderer(), &pixels, [0xff00ff00; 4]);
    drop(pixels);
    dispatcher
        .as_source_mut()
        .server_mut()
        .set_appearance(Default::default());
    let old_done = Arc::new(AtomicBool::new(false));
    surface.frame(&ime.queue.handle(), old_done.clone());
    surface.commit();
    sync(loop_, runtime, &mut ime);
    let stale = compose_callbacks(loop_, runtime, dispatcher, &sid);
    first.client.socket.shutdown(Shutdown::Both).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while dispatcher
        .as_source_ref()
        .server()
        .window(&first.owner)
        .is_some()
    {
        assert!(Instant::now() < deadline, "input client did not disconnect");
        loop_.dispatch(Duration::from_millis(20), runtime).unwrap();
    }
    sync(loop_, runtime, &mut ime);
    let mut second = App::new(loop_, runtime, dispatcher, (20, 4));
    second.enable(loop_, runtime, dispatcher);
    sync(loop_, runtime, &mut ime);
    assert_eq!(ime.probe.input_method.rectangle, Some((0, -2, 2, 2)));
    let pixels = dispatcher
        .as_source_ref()
        .server()
        .scene_render_elements(runtime.output.renderer(), None, (23, 10).into(), 1.0.into())
        .unwrap();
    check_gpu_pixels(runtime.output.renderer(), &pixels, [0xff00ff00; 4]);
    drop(pixels);
    assert_eq!(
        dispatcher
            .as_source_mut()
            .server_mut()
            .send_frame_callbacks(stale, Duration::from_millis(1)),
        0
    );
    assert!(!old_done.load(Ordering::Relaxed));
    let done = Arc::new(AtomicBool::new(false));
    surface.frame(&ime.queue.handle(), done.clone());
    surface.commit();
    sync(loop_, runtime, &mut ime);
    let callbacks = compose_callbacks(loop_, runtime, dispatcher, &sid);
    assert_eq!(
        dispatcher
            .as_source_mut()
            .server_mut()
            .send_frame_callbacks(callbacks, Duration::from_millis(2)),
        2
    );
    sync(loop_, runtime, &mut ime);
    assert!(done.load(Ordering::Relaxed) && old_done.load(Ordering::Relaxed));
    assert_eq!(
        second.client.probe.keyboard.surface.as_ref(),
        Some(&second.surface.id())
    );
    // A centered fullscreen parent must move its live input popup with it.
    second.top.set_fullscreen(None);
    sync(loop_, runtime, &mut second.client);
    second
        .xdg
        .ack_configure(*second.client.probe.configures.last().unwrap());
    second.surface.commit();
    sync(loop_, runtime, &mut second.client);
    let logical_size = configuration
        .size
        .to_f64()
        .to_logical(configuration.scale)
        .to_i32_round::<i32>();
    let popup_origin = ((logical_size.w - 12) / 2 + 3, (logical_size.h - 8) / 2 + 6);
    let pixels = dispatcher
        .as_source_ref()
        .server()
        .scene_render_elements(
            runtime.output.renderer(),
            None,
            popup_origin.into(),
            1.0.into(),
        )
        .unwrap();
    check_gpu_pixels(runtime.output.renderer(), &pixels, [0xff00ff00; 4]);
    drop(pixels);
    assert_eq!(
        dispatcher.as_source_ref().server().keyboard_focus(),
        Some(&second.owner)
    );
    second.top.unset_fullscreen();
    sync(loop_, runtime, &mut second.client);
    second
        .xdg
        .ack_configure(*second.client.probe.configures.last().unwrap());
    second.surface.commit();
    sync(loop_, runtime, &mut second.client);
    let pixels = dispatcher
        .as_source_ref()
        .server()
        .scene_render_elements(runtime.output.renderer(), None, (23, 10).into(), 1.0.into())
        .unwrap();
    check_gpu_pixels(runtime.output.renderer(), &pixels, [0xff00ff00; 4]);
    drop(pixels);
    second.text.disable();
    second.text.commit();
    sync(loop_, runtime, &mut second.client);
    sync(loop_, runtime, &mut ime);
    fractional.destroy();
    view.destroy();
    role.destroy();
    surface.destroy();
    green.destroy();
    method.destroy();
    sync(loop_, runtime, &mut ime);
    second.text.destroy();
    second.top.destroy();
    second.xdg.destroy();
    second.surface.destroy();
    second.buffer.destroy();
    sync(loop_, runtime, &mut second.client);
    dispatcher
        .as_source_mut()
        .server_mut()
        .set_keyboard_focus(Some(restore));
    // Keep the original focused-role teardown case armed after temporary clients.
    dispatcher.as_source_mut().server_mut().keyboard_key(
        smithay::input::keyboard::Keycode::new(38),
        smithay::backend::input::KeyState::Pressed,
        smithay::backend::input::InputTime::now(),
    );
    println!(
        "passed: input-method composition, persistent candidate GLES pixels, fractional output constraints, parent disconnect/recreation and frame ownership"
    );
}
