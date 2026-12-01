use super::*;
use crate::wayland::{OutputConfiguration, WindowMode};
use smithay::backend::input::InputTime;

mod preferred;

const RED: u32 = 0xffff0000;
const BLUE: u32 = 0xff0000ff;
const GREEN: u32 = 0xff00ff00;
const BLACK: u32 = 0xff000000;
pub(super) type Scales = Arc<Mutex<Vec<(u32, u32)>>>;

impl Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, Scales> for Probe {
    fn event(
        _: &mut Self,
        object: &wp_fractional_scale_v1::WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        log: &Scales,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let wp_fractional_scale_v1::Event::PreferredScale { scale } = event else {
            panic!("unexpected fractional-scale event");
        };
        log.lock().unwrap().push((object.id().protocol_id(), scale));
    }
}

fn viewport(client: &TestClient, surface: &wl_surface::WlSurface) -> wp_viewport::WpViewport {
    client
        .probe
        .viewporter
        .as_ref()
        .unwrap()
        .get_viewport(surface, &client.queue.handle(), ())
}
pub(super) fn fractional(
    client: &TestClient,
    surface: &wl_surface::WlSurface,
    log: &Scales,
) -> wp_fractional_scale_v1::WpFractionalScaleV1 {
    client
        .probe
        .fractional_scale
        .as_ref()
        .unwrap()
        .get_fractional_scale(surface, &client.queue.handle(), log.clone())
}
fn take(log: &Scales) -> Vec<(u32, u32)> {
    std::mem::take(&mut *log.lock().unwrap())
}
fn output(server: &mut WaylandServer, scale: f64) {
    let configuration = OutputConfiguration {
        transform: smithay::utils::Transform::Normal,
        refresh_millihertz: 0,
        size: (12, 8).into(),
        scale,
        location: (0, 0).into(),
    };
    if server.output_configuration().is_some() {
        server.configure_output(&server.output_identity().unwrap(), configuration);
    } else {
        server.publish_output(OutputDescription::nested(), configuration);
    }
}
fn image(client: &TestClient, size: (i32, i32), color: u32) -> TestBuffer {
    let image = client.buffer(size.0, size.1, wl_shm::Format::Xrgb8888);
    write_pixels(&image.file, 0, &vec![color; (size.0 * size.1) as usize]);
    image
}

#[test]
fn preferred_scale_tracks_wire_values_without_mutating_content_and_survives_output_absence() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let surface = client.create_surface();
    let log = Scales::default();
    let scale = fractional(&client, &surface, &log);
    let buffer = image(&client, (6, 4), RED);
    let view = viewport(&client, &surface);
    view.set_destination(3, 2);
    buffer.attach(&surface);
    surface.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &surface).id();
    assert!(take(&log).is_empty());
    output(&mut server, 1.5);
    client.sync(&mut server);
    assert_eq!(take(&log), [(scale.id().protocol_id(), 180)]);
    output(&mut server, 1.5001);
    client.sync(&mut server);
    assert!(take(&log).is_empty());
    output(&mut server, 1.25);
    client.sync(&mut server);
    assert_eq!(take(&log), [(scale.id().protocol_id(), 150)]);
    assert_eq!(server.surface_content(&id).unwrap().view.dst, (3, 2).into());
    assert_eq!(server.surface_content(&id).unwrap().buffer_scale, 1);
    server.remove_output(&server.output_identity().unwrap());
    scale.destroy();
    let replacement = fractional(&client, &surface, &log);
    let waiting_surface = client.create_surface();
    let waiting = fractional(&client, &waiting_surface, &log);
    client.sync(&mut server);
    assert_eq!(take(&log), [(replacement.id().protocol_id(), 150)]);
    // Destroying a manager does not destroy its per-surface children.
    client.probe.fractional_scale.as_ref().unwrap().destroy();
    client.probe.viewporter.as_ref().unwrap().destroy();
    output(&mut server, 1.75);
    client.sync(&mut server);
    let mut events = take(&log);
    events.sort_unstable();
    let mut expected = [
        (replacement.id().protocol_id(), 210),
        (waiting.id().protocol_id(), 210),
    ];
    expected.sort_unstable();
    assert_eq!(events, expected);
    view.set_source(0.0, 0.0, 3.0, 2.0);
    surface.commit();
    client.sync(&mut server);
    assert_eq!(
        server.surface_content(&id).unwrap().view.src.size,
        (3., 2.).into()
    );
    surface.destroy();
    waiting_surface.destroy();
    client.sync(&mut server);
    output(&mut server, 2.0);
    client.sync(&mut server);
    assert!(take(&log).is_empty());
    replacement.destroy();
    waiting.destroy();
    view.destroy();
    client.sync(&mut server);
}

#[test]
fn viewport_crops_after_transform_and_buffer_scale_and_only_commits_change_content() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let surface = client.create_surface();
    let view = viewport(&client, &surface);
    // Out-of-buffer is checked only when non-null content is applied.
    view.set_source(1000., 0., 1., 1.);
    surface.commit();
    client.sync(&mut server);
    let buffer = image(&client, (8, 4), RED);
    write_pixels(
        &buffer.file,
        0,
        &[RED, RED, RED, RED, BLUE, BLUE, BLUE, BLUE].repeat(4),
    );
    surface.set_buffer_transform(ClientTransform::_180);
    surface.set_buffer_scale(2);
    view.set_source(0.5, 0.0, 1.0, 2.0);
    view.set_destination(4, 1);
    buffer.attach(&surface);
    surface.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &surface).id();
    let mut renderer = PixmanRenderer::new().unwrap();
    let old = import(&server, &id, &mut renderer);
    assert_eq!(render_pixels(&mut renderer, &old), [BLUE; 4]);
    view.set_source(2.0, 0.0, 2.0, 2.0);
    view.set_destination(2, 1);
    client.sync(&mut server);
    let pending = import(&server, &id, &mut renderer);
    assert_eq!(render_pixels(&mut renderer, &pending), [BLUE; 4]);
    surface.commit();
    client.sync(&mut server);
    let current = import(&server, &id, &mut renderer);
    assert_eq!(render_pixels(&mut renderer, &current), [RED; 2]);
    assert_eq!(render_pixels(&mut renderer, &old), [BLUE; 4]);
    view.destroy();
    client.sync(&mut server);
    assert_eq!(server.surface_content(&id).unwrap().view.dst, (2, 1).into());
    surface.commit();
    client.sync(&mut server);
    let restored = import(&server, &id, &mut renderer);
    assert_eq!(
        render_pixels(&mut renderer, &restored),
        [BLUE, BLUE, RED, RED, BLUE, BLUE, RED, RED]
    );
    let recreated = viewport(&client, &surface);
    recreated.set_destination(2, 1);
    surface.commit();
    client.sync(&mut server);
    assert_eq!(server.surface_content(&id).unwrap().view.dst, (2, 1).into());
}

#[test]
fn synchronized_viewports_share_scene_geometry_damage_and_subsurface_lifecycle() {
    let mut server = WaylandServer::new().unwrap();
    output(&mut server, 1.0);
    let mut client = TestClient::connect(&mut server);
    let parent = Native::new(&client);
    let red = image(&client, (4, 1), RED);
    parent.map(&mut client, &mut server, &red);
    let owner = parent.id(&server, &client);
    server.place_window(&owner, (0, 0).into());
    let child = client.create_surface();
    let role = client.subsurface(&child, &parent.surface);
    let child_view = viewport(&client, &child);
    let buffer = image(&client, (4, 1), GREEN);
    write_pixels(&buffer.file, 0, &[GREEN, GREEN, BLUE, BLUE]);
    child_view.set_source(2.0, 0.0, 2.0, 1.0);
    child_view.set_destination(2, 1);
    buffer.attach(&child);
    child.commit();
    parent.surface.commit();
    client.sync(&mut server);
    let mut canvas = scene::Canvas::new((4, 1), (0, 0), 1.0);
    assert_eq!(canvas.draw(&server).0, [BLUE, BLUE, RED, RED]);
    child_view.set_source(0.0, 0.0, 2.0, 1.0);
    child_view.set_destination(1, 1);
    child.commit();
    client.sync(&mut server);
    let (pixels, changed) = canvas.draw(&server);
    assert_eq!(pixels, [BLUE, BLUE, RED, RED]);
    assert!(!changed);
    parent.surface.commit();
    client.sync(&mut server);
    let (pixels, changed) = canvas.draw(&server);
    assert_eq!(pixels, [GREEN, RED, RED, RED]);
    assert!(changed);
    assert_eq!(
        server.window_under((0.5, 0.5).into()).unwrap().surface,
        client.server_surface(&server, &child).id()
    );
    assert_eq!(
        server.window_under((1.5, 0.5).into()).unwrap().surface,
        owner.surface
    );
    role.destroy();
    client.sync(&mut server);
    assert_eq!(canvas.draw(&server).0, [RED; 4]);
    let _role = client.subsurface(&child, &parent.surface);
    child.commit();
    parent.surface.commit();
    client.sync(&mut server);
    assert_eq!(canvas.draw(&server).0, [GREEN, RED, RED, RED]);
    child.attach(None, 0, 0);
    child.commit();
    parent.surface.commit();
    client.sync(&mut server);
    assert_eq!(canvas.draw(&server).0, [RED; 4]);
}

#[test]
fn viewport_destination_drives_native_geometry_pointer_and_constrained_modes() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let native = Native::new(&client);
    let view = viewport(&client, &native.surface);
    view.set_destination(3, 2);
    let buffer = image(&client, (6, 4), BLUE);
    native.map(&mut client, &mut server, &buffer);
    let id = native.id(&server, &client);
    server.place_window(&id, (10, 20).into());
    assert_eq!(
        server.window(&id).unwrap().geometry().unwrap().size,
        (3, 2).into()
    );
    let hit = server.window_under((12.5, 21.5).into()).unwrap();
    assert_eq!(hit.position, (2.5, 1.5).into());
    assert!(server.window_under((13.5, 21.5).into()).is_none());
    server.pointer_motion((15.5, 23.5).into(), InputTime::now());
    assert!(server.pointer_focus().is_none());
    view.set_destination(6, 4);
    client.sync(&mut server);
    assert!(server.pointer_focus().is_none());
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(server.pointer_focus(), Some(id.surface.clone()));
    assert_eq!(
        server.window_under((15.5, 23.5).into()).unwrap().position,
        (5.5, 3.5).into()
    );
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            refresh_millihertz: 0,
            size: (4, 3).into(),
            scale: 1.0,
            location: (0, 0).into(),
        },
    );
    native.top.set_maximized();
    client.sync(&mut server);
    native
        .xdg
        .ack_configure(*native.events.lock().unwrap().serials.last().unwrap());
    view.set_destination(4, 3);
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Maximized);
    assert_eq!(
        server.window(&id).unwrap().geometry().unwrap().size,
        (4, 3).into()
    );
    native.top.set_fullscreen(None);
    client.sync(&mut server);
    native
        .xdg
        .ack_configure(*native.events.lock().unwrap().serials.last().unwrap());
    view.set_destination(2, 1);
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(server.window(&id).unwrap().location(), Some((1, 1).into()));
    assert_eq!(
        server.window_under((1.5, 1.5).into()).unwrap().position,
        (0.5, 0.5).into()
    );
    let mut canvas = scene::Canvas::new((4, 3), (0, 0), 1.0);
    assert_eq!(
        canvas.draw(&server).0,
        [
            BLACK, BLACK, BLACK, BLACK, BLACK, BLUE, BLUE, BLACK, BLACK, BLACK, BLACK, BLACK
        ]
    );
    native.surface.attach(None, 0, 0);
    native.surface.commit();
    client.sync(&mut server);
    native.map(&mut client, &mut server, &buffer);
    assert_eq!(
        server.window(&id).unwrap().geometry().unwrap().size,
        (2, 1).into()
    );
    assert!(server.window(&id).unwrap().location().is_none());
    native.surface.attach(None, 0, 0);
    native.surface.commit();
    native.top.destroy();
    native.xdg.destroy();
    client.sync(&mut server);
    let replacement = Native::on_surface(&client, native.surface.clone());
    replacement.map(&mut client, &mut server, &buffer);
    let replacement_id = replacement.id(&server, &client);
    assert!(server.window(&id).is_none());
    assert_eq!(
        server
            .window(&replacement_id)
            .unwrap()
            .geometry()
            .unwrap()
            .size,
        (2, 1).into()
    );
    view.destroy();
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(
        server
            .window(&replacement_id)
            .unwrap()
            .geometry()
            .unwrap()
            .size,
        (6, 4).into()
    );
}

#[test]
fn viewport_protocol_errors_disconnect_only_the_offender_and_name_the_responsible_object() {
    let mut server = WaylandServer::new().unwrap();
    let mut healthy = TestClient::connect(&mut server);
    for case in 0..12 {
        let mut client = TestClient::connect(&mut server);
        let surface = client.create_surface();
        let buffer = image(&client, (4, 2), RED);
        if case == 9 {
            buffer.attach(&surface);
            surface.commit();
            client.sync(&mut server);
        }
        let view = viewport(&client, &surface);
        let (interface, code) = match case {
            0 => {
                let _duplicate = viewport(&client, &surface);
                ("wp_viewporter", wp_viewporter::Error::ViewportExists as u32)
            }
            1 => {
                let log = Scales::default();
                let _first = fractional(&client, &surface, &log);
                let _second = fractional(&client, &surface, &log);
                (
                    "wp_fractional_scale_manager_v1",
                    wp_fractional_scale_manager_v1::Error::FractionalScaleExists as u32,
                )
            }
            2 => {
                view.set_source(-1., 0., 2., 1.);
                ("wp_viewport", wp_viewport::Error::BadValue as u32)
            }
            3 => {
                view.set_destination(0, 1);
                ("wp_viewport", wp_viewport::Error::BadValue as u32)
            }
            4 => {
                view.set_source(0., 0., 1.5, 1.);
                buffer.attach(&surface);
                surface.commit();
                ("wp_viewport", wp_viewport::Error::BadSize as u32)
            }
            5 => {
                view.set_source(3., 0., 2., 1.);
                buffer.attach(&surface);
                surface.commit();
                ("wp_viewport", wp_viewport::Error::OutOfBuffer as u32)
            }
            6 => {
                surface.set_buffer_scale(2);
                view.set_source(1., 0., 2., 1.);
                buffer.attach(&surface);
                surface.commit();
                ("wp_viewport", wp_viewport::Error::OutOfBuffer as u32)
            }
            7 => {
                surface.destroy();
                view.set_destination(2, 1);
                ("wp_viewport", wp_viewport::Error::NoSurface as u32)
            }
            8 => {
                surface.destroy();
                view.set_source(0., 0., 2., 1.);
                ("wp_viewport", wp_viewport::Error::NoSurface as u32)
            }
            9 => {
                view.set_source(0., 0., 1.5, 1.);
                buffer.attach(&surface);
                surface.commit();
                ("wp_viewport", wp_viewport::Error::BadSize as u32)
            }
            10 => {
                surface.destroy();
                view.set_destination(0, 1);
                ("wp_viewport", wp_viewport::Error::NoSurface as u32)
            }
            _ => {
                surface.destroy();
                view.set_source(-1., 0., 2., 1.);
                ("wp_viewport", wp_viewport::Error::NoSurface as u32)
            }
        };
        client.connection.flush().unwrap();
        server.dispatch().unwrap();
        assert!(
            client.data.upgrade().is_none(),
            "case {case} accepted invalid viewport state"
        );
        assert!(
            client.queue.blocking_dispatch(&mut client.probe).is_err(),
            "case {case}"
        );
        let error = client.connection.protocol_error().unwrap();
        assert_eq!(error.object_interface, interface, "case {case}");
        assert_eq!(error.code, code, "case {case}");
        healthy.sync(&mut server);
        assert!(client.data.upgrade().is_none());
    }
}

#[test]
fn fractional_source_validation_waits_for_synchronized_state_application() {
    let mut server = WaylandServer::new().unwrap();
    let mut healthy = TestClient::connect(&mut server);
    for apply_invalid in [false, true] {
        let mut client = TestClient::connect(&mut server);
        let parent = client.create_surface();
        let child = client.create_surface();
        let _role = client.subsurface(&child, &parent);
        let view = viewport(&client, &child);
        let buffer = image(&client, (4, 2), BLUE);
        view.set_source(0., 0., 1.5, 1.);
        buffer.attach(&child);
        child.commit();
        client.sync(&mut server);
        assert!(client.data.upgrade().is_some());
        let id = client.server_surface(&server, &child).id();
        assert!(server.surface_content(&id).is_none());
        if !apply_invalid {
            view.set_destination(2, 1);
            child.commit();
        }
        parent.commit();
        if apply_invalid {
            client.connection.flush().unwrap();
            server.dispatch().unwrap();
            assert!(client.data.upgrade().is_none());
            assert!(client.queue.blocking_dispatch(&mut client.probe).is_err());
            assert_eq!(
                client.connection.protocol_error().unwrap().code,
                wp_viewport::Error::BadSize as u32
            );
            healthy.sync(&mut server);
        } else {
            client.sync(&mut server);
            let mut renderer = PixmanRenderer::new().unwrap();
            let element = import(&server, &id, &mut renderer);
            assert_eq!(render_pixels(&mut renderer, &element), [BLUE; 2]);
        }
    }
}

#[test]
fn surface_damage_is_translated_through_the_committed_viewport_source() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let native = Native::new(&client);
    let view = viewport(&client, &native.surface);
    view.set_source(2., 0., 2., 1.);
    view.set_destination(4, 1);
    let buffer = image(&client, (6, 1), RED);
    native.map(&mut client, &mut server, &buffer);
    let owner = native.id(&server, &client);
    server.place_window(&owner, (0, 0).into());
    let mut canvas = scene::Canvas::new((4, 1), (0, 0), 1.0);
    assert_eq!(canvas.draw(&server).0, [RED; 4]);
    write_pixels(&buffer.file, 3 * 4, &[BLUE]);
    native.surface.attach(Some(&buffer.proxy), 0, 0);
    native.surface.damage(2, 0, 2, 1);
    native.surface.commit();
    client.sync(&mut server);
    let (pixels, changed) = canvas.draw(&server);
    assert_eq!(pixels, [RED, RED, BLUE, BLUE]);
    assert!(changed);
    assert!(!canvas.draw(&server).1);
}
