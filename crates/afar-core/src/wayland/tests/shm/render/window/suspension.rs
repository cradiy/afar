use super::*;
use crate::wayland::{WindowMode, WindowModeAction, tests::output_power::Controller};
use smithay::backend::winit::WinitEvent;
use wayland_protocols_wlr::output_power_management::v1::client::zwlr_output_power_v1::Mode;

mod viewport;

fn configuration() -> OutputConfiguration {
    OutputConfiguration {
        transform: smithay::utils::Transform::Normal,
        size: (8, 4).into(),
        scale: 1.,
        refresh_millihertz: 0,
        location: (0, 0).into(),
    }
}

fn app(client: &mut TestClient, server: &mut WaylandServer) -> (Native, WindowId, TestBuffer) {
    let native = Native::new(client);
    let image = scene::solid(client, (4, 2), 0xffff0000);
    native.map(client, server, &image);
    let id = native.id(server, client);
    server.place_window(&id, (0, 0).into());
    (native, id, image)
}

fn assert_suspended(native: &Native, suspended: bool) {
    assert_eq!(
        mode::latest(native)
            .2
            .contains(&(xdg_toplevel::State::Suspended as u32)),
        suspended
    );
}

#[test]
fn inherited_minimization_and_late_mode_commits_preserve_the_latest_suspension_intent() {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(OutputDescription::nested(), configuration());
    let mut client = TestClient::connect(&mut server);
    let (parent, parent_id, _red) = app(&mut client, &mut server);
    let (child, child_id, _green) = app(&mut client, &mut server);
    child.top.set_parent(Some(&parent.top));
    client.sync(&mut server);
    server.activate_window(&parent_id);
    server.change_window_mode(&parent_id, WindowModeAction::ToggleFullscreen);
    client.sync(&mut server);
    let fullscreen = mode::latest(&parent).0;
    assert!(server.set_window_minimized(&parent_id, true));
    client.sync(&mut server);
    assert_suspended(&parent, true);
    assert_suspended(&child, true);
    assert!(
        mode::latest(&parent)
            .2
            .contains(&(xdg_toplevel::State::Fullscreen as u32))
    );
    parent.xdg.ack_configure(fullscreen);
    let full = scene::solid(&client, (8, 4), 0xffff0000);
    full.attach(&parent.surface);
    parent.surface.commit();
    client.sync(&mut server);
    assert_eq!(
        server.window(&parent_id).unwrap().mode(),
        WindowMode::Fullscreen
    );
    assert_suspended(&parent, true);
    let count = parent.events.lock().unwrap().serials.len();
    assert!(!server.set_window_minimized(&parent_id, true));
    client.sync(&mut server);
    assert_eq!(parent.events.lock().unwrap().serials.len(), count);
    server.set_window_minimized(&child_id, true);
    server.set_window_minimized(&parent_id, false);
    client.sync(&mut server);
    assert_suspended(&parent, false);
    assert_suspended(&child, true);
    assert!(
        mode::latest(&parent)
            .2
            .contains(&(xdg_toplevel::State::Fullscreen as u32))
    );
    parent.xdg.ack_configure(mode::latest(&parent).0);
    parent.surface.commit();
    client.sync(&mut server);
    assert_suspended(&parent, false);
    server.set_window_minimized(&child_id, false);
    client.sync(&mut server);
    assert_suspended(&child, false);
}

#[test]
fn power_admission_resumes_clients_before_presentation_and_failed_requests_restore_the_hint() {
    let mut server = WaylandServer::new().unwrap();
    server.enable_output_power();
    server.publish_output(OutputDescription::nested(), configuration());
    let mut client = TestClient::connect(&mut server);
    let (native, _id, _image) = app(&mut client, &mut server);
    assert!(
        !server
            .output_identity()
            .is_some_and(|output| server.output_powered(&output))
    );
    assert_suspended(&native, false);
    let mut controller = Controller::new(&mut server);
    let (power, _log) = controller.control(&mut server, 0);
    power.set_mode(Mode::Off);
    controller.client.sync(&mut server);
    client.sync(&mut server);
    assert_suspended(&native, true);
    server.set_output_powered(&server.output_identity().unwrap(), false);
    power.set_mode(Mode::On);
    controller.client.sync(&mut server);
    client.sync(&mut server);
    assert_eq!(
        server
            .output_identity()
            .and_then(|output| server.output_power_request(&output)),
        Some(true)
    );
    assert!(
        !server
            .output_identity()
            .is_some_and(|output| server.output_powered(&output))
    );
    assert_suspended(&native, false);
    server.set_output_powered(&server.output_identity().unwrap(), false);
    client.sync(&mut server);
    assert_suspended(&native, false);
    server.fail_output_power(&server.output_identity().unwrap(), false);
    client.sync(&mut server);
    assert_suspended(&native, true);
    server.fail_output_power(&server.output_identity().unwrap(), true);
    client.sync(&mut server);
    assert_suspended(&native, false);
}

#[test]
fn lock_output_and_backend_suspension_compose_without_treating_input_focus_loss_as_hidden() {
    let mut server = WaylandServer::new().unwrap();
    server.enable_session_lock();
    server.publish_output(OutputDescription::nested(), configuration());
    let mut client = TestClient::connect(&mut server);
    let (native, _id, _image) = app(&mut client, &mut server);
    let (minimized, minimized_id, _other) = app(&mut client, &mut server);
    server.set_window_minimized(&minimized_id, true);
    server.set_input_active(false);
    client.sync(&mut server);
    assert_suspended(&native, false);
    assert_suspended(&minimized, true);
    server.set_rendering_active(false);
    server.set_input_active(true);
    client.sync(&mut server);
    assert_suspended(&native, true);
    server.set_rendering_active(true);
    client.sync(&mut server);
    assert_suspended(&native, false);
    let before = server.output_configuration();
    server.handle_output_event(
        &WinitEvent::Resized {
            size: (0, 4).into(),
            scale_factor: 1.,
        },
        (0, 0).into(),
    );
    client.sync(&mut server);
    assert_suspended(&native, true);
    assert_eq!(server.output_configuration(), before);
    server.handle_output_event(
        &WinitEvent::Resized {
            size: (8, 4).into(),
            scale_factor: 1.,
        },
        (0, 0).into(),
    );
    client.sync(&mut server);
    assert_suspended(&native, false);
    let mut locker = session_lock::Locker::new(&mut server);
    client.sync(&mut server);
    assert_suspended(&native, true);
    locker.map(&mut server);
    locker.confirm(&mut server);
    locker.unlock(&mut server);
    client.sync(&mut server);
    assert_suspended(&native, false);
    assert_suspended(&minimized, true);
    server.remove_output(&server.output_identity().unwrap());
    client.sync(&mut server);
    assert_suspended(&native, true);
    server.publish_output(OutputDescription::nested(), configuration());
    client.sync(&mut server);
    assert_suspended(&native, false);
    assert_suspended(&minimized, true);
    let locker = session_lock::Locker::new(&mut server);
    locker.client.socket.shutdown(Shutdown::Both).unwrap();
    client.sync(&mut server);
    server.set_rendering_active(false);
    server.set_rendering_active(true);
    client.sync(&mut server);
    assert!(server.session_locked());
    assert_suspended(&native, true);
}

#[derive(Clone)]
struct ShellVersion {
    version: u32,
    shell: Arc<Mutex<Option<xdg_wm_base::XdgWmBase>>>,
}

impl Dispatch<wl_registry::WlRegistry, ShellVersion> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        requested: &ShellVersion,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
            && interface == "xdg_wm_base"
        {
            *requested.shell.lock().unwrap() = Some(registry.bind(name, requested.version, qh, ()));
        }
    }
}

#[test]
fn initial_and_remapped_roles_obey_suspension_without_early_configures_or_new_states_on_old_versions()
 {
    for version in [5, 6, 7] {
        let mut server = WaylandServer::new().unwrap();
        let mut client = TestClient::connect(&mut server);
        let requested = ShellVersion {
            version,
            shell: Default::default(),
        };
        client
            .connection
            .display()
            .get_registry(&client.queue.handle(), requested.clone());
        client.sync(&mut server);
        client.probe.xdg = requested.shell.lock().unwrap().take();
        let native = Native::new(&client);
        client.sync(&mut server);
        server.set_rendering_active(false);
        server.set_rendering_active(true);
        client.sync(&mut server);
        assert!(native.events.lock().unwrap().serials.is_empty());
        let old = native.initial(&mut client, &mut server);
        assert_suspended(&native, version >= 6);
        server.publish_output(OutputDescription::nested(), configuration());
        client.sync(&mut server);
        assert_suspended(&native, false);
        assert_eq!(native.events.lock().unwrap().serials.len(), 2);
        assert_eq!(native.events.lock().unwrap().bounds, [(0, 0, 0), (1, 8, 4)]);
        native.xdg.ack_configure(old);
        let image = pixels(&client, 4);
        image.attach(&native.surface);
        native.surface.commit();
        client.sync(&mut server);
        let id = native.id(&server, &client);
        assert!(server.window(&id).unwrap().is_mapped());
        assert_suspended(&native, false);
        native.surface.attach(None, 0, 0);
        native.surface.commit();
        client.sync(&mut server);
        server.set_rendering_active(false);
        let count = native.events.lock().unwrap().serials.len();
        client.sync(&mut server);
        assert_eq!(native.events.lock().unwrap().serials.len(), count);
        native.initial(&mut client, &mut server);
        assert_suspended(&native, version >= 6);
        server.set_rendering_active(true);
        client.sync(&mut server);
        assert_suspended(&native, false);
        let count = native.events.lock().unwrap().serials.len();
        client.sync(&mut server);
        assert_eq!(native.events.lock().unwrap().serials.len(), count);
    }
}

#[test]
fn scrolling_suspension_uses_the_windows_output_during_other_head_reconfiguration() {
    use crate::wayland::WindowPlacement;
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(OutputDescription::nested(), configuration());
    let first = server.output_identity().unwrap();
    let mut client = TestClient::connect(&mut server);
    let (left, left_id, image) = app(&mut client, &mut server);
    let second_configuration = OutputConfiguration {
        location: (20, 0).into(),
        ..configuration()
    };
    let second = super::output::additional(&mut server, "DP-1", second_configuration);
    server.state.outputs.focus(&second);
    let (_right, right_id, _right_image) = app(&mut client, &mut server);
    server.place_window(&right_id, (20, 0).into());
    server.set_keyboard_focus(Some(&right_id));
    let mapping = server.window(&left_id).unwrap().mapping().unwrap();
    let arrange = |server: &mut WaylandServer, x| {
        server
            .arrange_windows(|_| {
                vec![WindowPlacement::Scrolling {
                    target: mapping.clone(),
                    geometry: smithay::utils::Rectangle::new((x, 0).into(), (4, 2).into()),
                    mode_origin: (x, 0).into(),
                }]
            })
            .unwrap();
    };
    arrange(&mut server, 0);
    client.sync(&mut server);
    assert_suspended(&left, false);
    left.xdg.ack_configure(mode::latest(&left).0);
    image.attach(&left.surface);
    left.surface.commit();
    client.sync(&mut server);
    let configured = left.events.lock().unwrap().serials.len();
    server.configure_output(
        &second,
        OutputConfiguration {
            scale: 2.,
            size: (16, 8).into(),
            ..second_configuration
        },
    );
    client.sync(&mut server);
    assert_suspended(&left, false);
    assert_eq!(left.events.lock().unwrap().serials.len(), configured);
    arrange(&mut server, -12);
    client.sync(&mut server);
    assert_suspended(&left, true);
    server.configure_output(
        &first,
        OutputConfiguration {
            location: (-12, 0).into(),
            ..configuration()
        },
    );
    client.sync(&mut server);
    assert_suspended(&left, false);
    assert_eq!(server.output_identity(), Some(second));
}
