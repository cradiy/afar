use super::*;
use crate::wayland::WindowMode;

mod owner;

pub(super) fn assert_capabilities(bytes: &[u8]) {
    let mut capabilities: Vec<_> = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|bytes| u32::from_ne_bytes(*bytes))
        .collect();
    capabilities.sort_unstable();
    assert_eq!(
        capabilities,
        [
            xdg_toplevel::WmCapabilities::Maximize as u32,
            xdg_toplevel::WmCapabilities::Fullscreen as u32,
            xdg_toplevel::WmCapabilities::Minimize as u32,
        ]
    );
}

pub(super) fn output(
    server: &mut WaylandServer,
    size: (i32, i32),
    scale: f64,
    location: (i32, i32),
) {
    let configuration = OutputConfiguration {
        transform: smithay::utils::Transform::Normal,
        refresh_millihertz: 0,
        size: size.into(),
        scale,
        location: location.into(),
    };
    if server.output_configuration().is_some() {
        server.configure_output(&server.output_identity().unwrap(), configuration);
    } else {
        server.publish_output(OutputDescription::nested(), configuration);
    }
}

pub(super) fn latest(native: &Native) -> (u32, (i32, i32), Vec<u32>) {
    let events = native.events.lock().unwrap();
    (
        *events.serials.last().unwrap(),
        *events.sizes.last().unwrap(),
        events
            .states
            .last()
            .unwrap()
            .as_chunks::<4>()
            .0
            .iter()
            .map(|bytes| u32::from_ne_bytes(*bytes))
            .collect(),
    )
}

fn commit(
    native: &Native,
    client: &mut TestClient,
    server: &mut WaylandServer,
    serial: u32,
    size: (i32, i32),
) -> TestBuffer {
    native.xdg.ack_configure(serial);
    content(native, client, server, size)
}

fn content(
    native: &Native,
    client: &mut TestClient,
    server: &mut WaylandServer,
    size: (i32, i32),
) -> TestBuffer {
    let buffer = client.buffer(size.0 + 2, size.1 + 2, wl_shm::Format::Argb8888);
    write_pixels(
        &buffer.file,
        0,
        &vec![0xffff0000; ((size.0 + 2) * (size.1 + 2)) as usize],
    );
    // Decorations are outside the effective geometry used by configure sizes.
    native.xdg.set_window_geometry(1, 1, size.0, size.1);
    buffer.attach(&native.surface);
    native.surface.commit();
    client.sync(server);
    buffer
}

fn floating(client: &mut TestClient, server: &mut WaylandServer) -> (Native, WindowId, TestBuffer) {
    let native = Native::new(client);
    let serial = native.initial(client, server);
    let buffer = commit(&native, client, server, serial, (4, 3));
    let id = native.id(server, client);
    assert!(server.place_window(&id, (20, 30).into()));
    (native, id, buffer)
}

#[test]
fn maximization_and_immediate_restore_animate_from_the_last_presented_geometry() {
    use std::time::{Duration, Instant};

    let mut server = WaylandServer::new().unwrap();
    output(&mut server, (140, 100), 1., (0, 0));
    let mut client = TestClient::connect(&mut server);
    let native = Native::new(&client);
    let initial = native.initial(&mut client, &mut server);
    let _normal = commit(&native, &mut client, &mut server, initial, (46, 34));
    let id = native.id(&server, &client);
    assert!(server.place_window(&id, (32, 24).into()));
    server.enable_motion();
    let visual = |server: &WaylandServer| {
        let window = server.window(&id).unwrap();
        Rectangle::new(
            window.displayed_location().unwrap(),
            window.displayed_size().unwrap(),
        )
    };
    let mut canvas = super::scene::Canvas::new((140, 100), (0, 0), 1.);
    let before = visual(&server);
    let pixels = canvas.draw(&server).0;

    native.top.set_maximized();
    client.sync(&mut server);
    let (serial, size, _) = latest(&native);
    assert_eq!(visual(&server), before);
    let _maximized = commit(&native, &mut client, &mut server, serial, size);
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Maximized);
    assert_eq!(visual(&server), before);
    let start = Instant::now();
    assert!(server.advance_motion(start));
    assert!(server.advance_motion(start + Duration::from_millis(60)));
    let midway = visual(&server);
    assert!(midway.loc.x < before.loc.x && midway.loc.x > 0.);
    assert!(midway.size.w > before.size.w && midway.size.w < 140.);
    let (during, changed) = canvas.draw(&server);
    assert!(changed && during != pixels);
    let highlighted = midway.loc + smithay::utils::Point::from((2., 2.));
    assert_eq!(server.window_under(highlighted).unwrap().window, id);

    native.top.unset_maximized();
    client.sync(&mut server);
    let (serial, size, _) = latest(&native);
    let _restored = commit(&native, &mut client, &mut server, serial, size);
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Normal);
    let reversed = visual(&server);
    assert!((reversed.loc.x - midway.loc.x).abs() < 0.01);
    assert!((reversed.loc.y - midway.loc.y).abs() < 0.01);
    assert!((reversed.size.w - midway.size.w).abs() < 0.01);
    assert!((reversed.size.h - midway.size.h).abs() < 0.01);
    assert!(server.advance_motion(start + Duration::from_millis(80)));
    assert!(!server.advance_motion(start + Duration::from_secs(1)));
    assert_eq!(visual(&server), before);
    assert_eq!(canvas.draw(&server).0, pixels);
    assert!(!canvas.draw(&server).1);
}

#[test]
fn maximize_fullscreen_and_restore_apply_only_the_committed_configuration() {
    let mut server = WaylandServer::new().unwrap();
    output(&mut server, (12, 9), 1.5, (5, 7));
    let mut client = TestClient::connect(&mut server);
    let (native, id, _first) = floating(&mut client, &mut server);
    server.set_keyboard_focus(Some(&id));
    client.sync(&mut server);
    native.top.set_maximized();
    client.sync(&mut server);
    let (serial, size, states) = latest(&native);
    assert_eq!(size, (8, 6));
    assert!(states.contains(&(xdg_toplevel::State::Maximized as u32)));
    native.xdg.ack_configure(serial);
    client.sync(&mut server);
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Normal);
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((20, 30).into())
    );
    let _max = content(&native, &mut client, &mut server, size);
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Maximized);
    assert_eq!(server.window(&id).unwrap().location(), Some((5, 7).into()));
    assert!(!server.place_window(&id, (99, 99).into()));
    assert!(server.configure_window(&id, (4, 3).into()).is_none());
    native.top.set_fullscreen(None);
    client.sync(&mut server);
    let full_serial = latest(&native).0;
    let _full = commit(&native, &mut client, &mut server, full_serial, (4, 2));
    assert_eq!(server.window(&id).unwrap().location(), Some((7, 9).into()));
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Fullscreen);
    native.top.unset_maximized();
    native.top.set_maximized();
    client.sync(&mut server);
    assert!(
        latest(&native)
            .2
            .contains(&(xdg_toplevel::State::Fullscreen as u32))
    );
    assert!(
        !latest(&native)
            .2
            .contains(&(xdg_toplevel::State::Maximized as u32))
    );
    native.top.unset_fullscreen();
    client.sync(&mut server);
    let serial = latest(&native).0;
    let _max_again = commit(&native, &mut client, &mut server, serial, (8, 6));
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Maximized);
    native.top.unset_maximized();
    client.sync(&mut server);
    let (serial, size, _) = latest(&native);
    assert_eq!(size, (4, 3));
    let _restored = commit(&native, &mut client, &mut server, serial, size);
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Normal);
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((20, 30).into())
    );
    assert_eq!(server.keyboard_focus(), Some(&id));
}

#[test]
fn initial_modes_do_not_admit_windows_and_unknown_restore_size_is_client_chosen() {
    for fullscreen in [false, true] {
        let mut server = WaylandServer::new().unwrap();
        output(&mut server, (8, 6), 1.0, (2, 3));
        let mut client = TestClient::connect(&mut server);
        let native = Native::new(&client);
        if fullscreen {
            native.top.set_fullscreen(None);
        } else {
            native.top.set_maximized();
        }
        let serial = native.initial(&mut client, &mut server);
        assert_eq!(latest(&native).1, (8, 6));
        let _buffer = commit(&native, &mut client, &mut server, serial, (8, 6));
        let id = native.id(&server, &client);
        assert_eq!(server.window(&id).unwrap().location(), None);
        assert_eq!(server.stacked_windows().len(), 0);
        assert!(server.place_window(&id, (40, 50).into()));
        assert_eq!(server.window(&id).unwrap().location(), Some((2, 3).into()));
        assert!(server.keyboard_focus().is_none());
        if fullscreen {
            native.top.unset_fullscreen();
        } else {
            native.top.unset_maximized();
        }
        client.sync(&mut server);
        let (serial, size, _) = latest(&native);
        assert_eq!(size, (0, 0));
        let _restored = commit(&native, &mut client, &mut server, serial, (3, 2));
        assert_eq!(
            server.window(&id).unwrap().location(),
            Some((40, 50).into())
        );
    }
}

#[test]
fn mapped_windows_can_request_maximization_before_their_first_owner_placement() {
    let mut server = WaylandServer::new().unwrap();
    output(&mut server, (8, 6), 1., (2, 3));
    let mut client = TestClient::connect(&mut server);
    let native = Native::new(&client);
    let serial = native.initial(&mut client, &mut server);
    let _first = commit(&native, &mut client, &mut server, serial, (4, 3));
    let id = native.id(&server, &client);
    native.top.set_maximized();
    client.sync(&mut server);
    let (serial, size, _) = latest(&native);
    let _max = commit(&native, &mut client, &mut server, serial, size);
    assert_eq!(server.window(&id).unwrap().location(), None);
    assert!(server.place_window(&id, (40, 50).into()));
    assert_eq!(server.window(&id).unwrap().location(), Some((2, 3).into()));
    native.top.unset_maximized();
    client.sync(&mut server);
    let (serial, size, _) = latest(&native);
    assert_eq!(size, (4, 3));
    let _restored = commit(&native, &mut client, &mut server, serial, size);
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((40, 50).into())
    );
}

#[test]
fn delayed_commits_and_coalesced_requests_cannot_apply_future_geometry() {
    let mut server = WaylandServer::new().unwrap();
    output(&mut server, (8, 6), 1.0, (0, 0));
    let mut client = TestClient::connect(&mut server);
    let (native, id, _first) = floating(&mut client, &mut server);
    let old = server.configure_window(&id, (5, 4).into()).unwrap();
    client.sync(&mut server);
    let before = native.events.lock().unwrap().serials.len();
    native.top.set_maximized();
    native.top.set_maximized();
    native.top.set_fullscreen(None);
    native.top.unset_maximized();
    client.sync(&mut server);
    assert_eq!(native.events.lock().unwrap().serials.len(), before + 4);
    let (max_serial, _, states) = latest(&native);
    assert!(states.contains(&(xdg_toplevel::State::Maximized as u32)));
    let _late = commit(&native, &mut client, &mut server, old.into(), (5, 4));
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Normal);
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((20, 30).into())
    );
    let _max = commit(&native, &mut client, &mut server, max_serial, (8, 6));
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Maximized);
    let (full_serial, _, states) = latest(&native);
    assert_ne!(full_serial, max_serial);
    assert!(states.contains(&(xdg_toplevel::State::Fullscreen as u32)));
    // A content commit without a new ack still belongs to the old mode.
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Maximized);
    let _full = commit(&native, &mut client, &mut server, full_serial, (6, 4));
    native.top.unset_fullscreen();
    client.sync(&mut server);
    assert_eq!(latest(&native).1, (5, 4));
    let serial = latest(&native).0;
    let _restored = commit(&native, &mut client, &mut server, serial, (5, 4));
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((20, 30).into())
    );
}

#[test]
fn output_resize_removal_and_republication_do_not_resurrect_constrained_modes() {
    let mut server = WaylandServer::new().unwrap();
    output(&mut server, (8, 6), 1.0, (0, 0));
    let mut client = TestClient::connect(&mut server);
    let (native, id, _first) = floating(&mut client, &mut server);
    native.top.set_fullscreen(None);
    client.sync(&mut server);
    let old = latest(&native).0;
    output(&mut server, (18, 12), 1.5, (2, 4));
    let _old_full = commit(&native, &mut client, &mut server, old, (4, 2));
    assert_eq!(server.window(&id).unwrap().location(), Some((2, 2).into()));
    assert_eq!(latest(&native).1, (12, 8));
    let new = latest(&native).0;
    server.remove_output(&server.output_identity().unwrap());
    client.sync(&mut server);
    let restore = latest(&native).0;
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Normal);
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((20, 30).into())
    );
    output(&mut server, (20, 16), 2.0, (10, 20));
    let _stale = commit(&native, &mut client, &mut server, new, (12, 8));
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Normal);
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((20, 30).into())
    );
    let _restored = commit(&native, &mut client, &mut server, restore, (4, 3));
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Normal);
    native.top.set_maximized();
    client.sync(&mut server);
    let serial = latest(&native).0;
    let _max = commit(&native, &mut client, &mut server, serial, (10, 8));
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((10, 20).into())
    );
}

#[test]
fn unmap_and_role_recreation_discard_modes_and_restore_records() {
    let mut server = WaylandServer::new().unwrap();
    output(&mut server, (8, 6), 1.0, (0, 0));
    let mut client = TestClient::connect(&mut server);
    let (native, id, _first) = floating(&mut client, &mut server);
    native.top.set_maximized();
    client.sync(&mut server);
    let serial = latest(&native).0;
    let _max = commit(&native, &mut client, &mut server, serial, (8, 6));
    native.surface.attach(None, 0, 0);
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Normal);
    let serial = native.initial(&mut client, &mut server);
    assert_eq!(latest(&native).1, (0, 0));
    let _remap = commit(&native, &mut client, &mut server, serial, (3, 2));
    assert!(server.place_window(&id, (60, 70).into()));
    native.top.set_fullscreen(None);
    client.sync(&mut server);
    native.surface.attach(None, 0, 0);
    native.surface.commit();
    native.top.destroy();
    native.xdg.destroy();
    client.sync(&mut server);
    let replacement = Native::on_surface(&client, native.surface.clone());
    let serial = replacement.initial(&mut client, &mut server);
    assert_eq!(latest(&replacement).1, (0, 0));
    let _new = commit(&replacement, &mut client, &mut server, serial, (2, 1));
    assert!(server.window(&id).is_none());
    assert_eq!(
        server
            .window(&replacement.id(&server, &client))
            .unwrap()
            .mode(),
        WindowMode::Normal
    );
}

#[test]
fn invalid_maximized_or_oversize_fullscreen_geometry_disconnects_only_the_offender() {
    let mut server = WaylandServer::new().unwrap();
    output(&mut server, (8, 6), 1.0, (0, 0));
    let mut healthy = TestClient::connect(&mut server);
    let (_survivor, survivor, _buffer) = floating(&mut healthy, &mut server);
    for fullscreen in [false, true] {
        let mut bad = TestClient::connect(&mut server);
        let native = Native::new(&bad);
        if fullscreen {
            native.top.set_fullscreen(None);
        } else {
            native.top.set_maximized();
        }
        let serial = native.initial(&mut bad, &mut server);
        native.xdg.ack_configure(serial);
        let buffer = bad.buffer(if fullscreen { 9 } else { 7 }, 6, wl_shm::Format::Xrgb8888);
        buffer.attach(&native.surface);
        native.surface.commit();
        bad.connection.flush().unwrap();
        server.dispatch().unwrap();
        assert!(bad.queue.blocking_dispatch(&mut bad.probe).is_err());
        let error = bad.connection.protocol_error().unwrap();
        assert_eq!(error.object_interface, "xdg_wm_base");
        assert_eq!(error.code, xdg_wm_base::Error::InvalidSurfaceState as u32);
        healthy.sync(&mut server);
        assert!(server.window(&survivor).unwrap().is_mapped());
    }
}

#[test]
fn fullscreen_blocks_lower_pixels_input_holes_and_callbacks_without_reordering_groups() {
    use crate::composition::{OutputCompositor, OutputGeometry};
    use std::time::Duration;
    let mut server = WaylandServer::new().unwrap();
    output(&mut server, (8, 6), 1.0, (0, 0));
    let mut client = TestClient::connect(&mut server);
    let below = Native::new(&client);
    let red = client.buffer(12, 8, wl_shm::Format::Xrgb8888);
    write_pixels(&red.file, 0, &[0xffff0000; 96]);
    below.map(&mut client, &mut server, &red);
    let below_id = below.id(&server, &client);
    server.place_window(&below_id, (0, 0).into());
    let (native, id, _first) = floating(&mut client, &mut server);
    let above = Native::new(&client);
    let green = client.buffer(1, 1, wl_shm::Format::Xrgb8888);
    write_pixels(&green.file, 0, &[0xff00ff00]);
    above.map(&mut client, &mut server, &green);
    let above_id = above.id(&server, &client);
    server.place_window(&above_id, (0, 0).into());
    let stack = server
        .stacked_windows()
        .map(|window| window.id().clone())
        .collect::<Vec<_>>();
    native.top.set_fullscreen(None);
    client.sync(&mut server);
    let serial = latest(&native).0;
    native.xdg.ack_configure(serial);
    native.xdg.set_window_geometry(0, 0, 2, 2);
    let transparent = client.buffer(2, 2, wl_shm::Format::Argb8888);
    write_pixels(&transparent.file, 0, &[0, 0x80000080, 0, 0]);
    let region = client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_region(&client.queue.handle(), ());
    native.surface.set_input_region(Some(&region));
    region.destroy();
    transparent.attach(&native.surface);
    let events = Arc::new(Mutex::new(Vec::new()));
    client.request_frame(&below.surface, 1, &events);
    below.surface.commit();
    client.request_frame(&native.surface, 2, &events);
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(server.window(&id).unwrap().location(), Some((3, 2).into()));
    assert_eq!(
        server
            .stacked_windows()
            .map(|window| window.id().clone())
            .collect::<Vec<_>>(),
        stack
    );
    assert_eq!(
        server.window_under((0.5, 0.5).into()).unwrap().window,
        above_id
    );
    assert!(server.window_under((1.5, 0.5).into()).is_none());
    assert!(server.window_under((3.5, 2.5).into()).is_none());
    let mut renderer = PixmanRenderer::new().unwrap();
    let elements = server
        .scene_render_elements(&mut renderer, None, (0, 0).into(), 1.0.into())
        .unwrap();
    let mut image = renderer
        .create_buffer(Fourcc::Argb8888, (8, 6).into())
        .unwrap();
    let mut target = renderer.bind(&mut image).unwrap();
    let mut compositor = OutputCompositor::new(OutputGeometry {
        size: (8, 6).into(),
        scale: 1.0.into(),
        transform: Transform::Normal,
    });
    let result = compositor
        .render(
            &mut renderer,
            &mut target,
            0,
            &elements,
            Color32F::new(1.0, 1.0, 1.0, 1.0),
        )
        .unwrap();
    result.sync.wait().unwrap();
    drop(target);
    let pixels = read_pixels(&mut renderer, &mut image);
    assert_eq!(pixels[0], 0xff00ff00);
    assert_eq!(pixels[1], 0xff000000);
    assert_eq!(pixels[2 * 8 + 3], 0xff000000);
    assert_eq!(pixels[2 * 8 + 4], 0xff000080);
    let callbacks = server.capture_frame_callbacks(
        server.window(&below_id).unwrap().surface_id(),
        &result.states,
    );
    assert_eq!(
        server.send_frame_callbacks(callbacks, Duration::from_millis(5)),
        0
    );
    let callbacks =
        server.capture_frame_callbacks(server.window(&id).unwrap().surface_id(), &result.states);
    assert_eq!(
        server.send_frame_callbacks(callbacks, Duration::from_millis(5)),
        1
    );
    client.sync(&mut server);
    assert_eq!(*events.lock().unwrap(), [(2, 5)]);
    // Moving a full column offscreen must move its opaque backdrop and input
    // boundary too, including after an ordinary client redraw.
    let mapping = server.window(&id).unwrap().mapping().unwrap();
    let restore = server.window(&id).unwrap().floating_geometry().unwrap();
    server
        .arrange_windows(|_| {
            vec![WindowPlacement::Scrolling {
                target: mapping.clone(),
                geometry: restore,
                mode_origin: (-8, 0).into(),
            }]
        })
        .unwrap();
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(server.window(&id).unwrap().location(), Some((-5, 2).into()));
    assert_eq!(
        server.window_under((1.5, 0.5).into()).unwrap().window,
        below_id
    );
    let shifted = server
        .scene_render_elements(&mut renderer, None, (0, 0).into(), 1.0.into())
        .unwrap();
    let mut target = renderer.bind(&mut image).unwrap();
    let result = compositor
        .render(
            &mut renderer,
            &mut target,
            1,
            &shifted,
            Color32F::new(1., 1., 1., 1.),
        )
        .unwrap();
    result.sync.wait().unwrap();
    drop(target);
    let shifted_pixels = read_pixels(&mut renderer, &mut image);
    assert_eq!(
        server
            .capture_scene_frame_callbacks(None, &result.states)
            .len(),
        1,
        "an offscreen fullscreen backdrop blocked the visible lower client's frame pacing"
    );
    assert_eq!(shifted_pixels[0], 0xff00ff00);
    assert!(
        shifted_pixels[1..].iter().all(|pixel| *pixel == 0xffff0000),
        "an offscreen fullscreen backdrop obscured lower content"
    );
    server
        .arrange_windows(|_| vec![WindowPlacement::RestoreFloating { target: mapping }])
        .unwrap();
    // The new border blocks an already stationary pointer before client resize.
    server.pointer_motion(
        (10.5, 7.5).into(),
        smithay::backend::input::InputTime::now(),
    );
    assert_eq!(server.pointer_focus(), Some(below_id.surface.clone()));
    output(&mut server, (12, 8), 1.0, (0, 0));
    assert!(server.pointer_focus().is_none());
    assert_eq!(server.window(&id).unwrap().location(), Some((3, 2).into()));
    let mut expanded_image = renderer
        .create_buffer(Fourcc::Argb8888, (12, 8).into())
        .unwrap();
    let mut expanded_target = renderer.bind(&mut expanded_image).unwrap();
    let mut expanded_output = OutputCompositor::new(OutputGeometry {
        size: (12, 8).into(),
        scale: 1.0.into(),
        transform: Transform::Normal,
    });
    let expanded = server
        .scene_render_elements(&mut renderer, None, (0, 0).into(), 1.0.into())
        .unwrap();
    let result = expanded_output
        .render(
            &mut renderer,
            &mut expanded_target,
            0,
            &expanded,
            Color32F::new(1., 1., 1., 1.),
        )
        .unwrap();
    result.sync.wait().unwrap();
    drop(expanded_target);
    assert_eq!(
        read_pixels(&mut renderer, &mut expanded_image)[95],
        0xff000000
    );
    client.sync(&mut server);
    native.xdg.ack_configure(latest(&native).0);
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(server.window(&id).unwrap().location(), Some((5, 3).into()));
    // Returning to floating exposes the old callback instead of discarding it.
    native.top.unset_fullscreen();
    client.sync(&mut server);
    let serial = latest(&native).0;
    let _restored = commit(&native, &mut client, &mut server, serial, (4, 3));
    let elements = server
        .scene_render_elements(&mut renderer, None, (0, 0).into(), 1.0.into())
        .unwrap();
    let mut target = renderer.bind(&mut image).unwrap();
    let result = compositor
        .render(
            &mut renderer,
            &mut target,
            1,
            &elements,
            Color32F::new(1.0, 1.0, 1.0, 1.0),
        )
        .unwrap();
    result.sync.wait().unwrap();
    let callbacks = server.capture_frame_callbacks(
        server.window(&below_id).unwrap().surface_id(),
        &result.states,
    );
    assert_eq!(
        server.send_frame_callbacks(callbacks, Duration::from_millis(6)),
        1
    );
}

#[test]
fn mode_requests_cancel_resize_and_restore_obeys_committed_floating_limits() {
    use smithay::backend::input::{ButtonState, InputTime};
    let mut server = WaylandServer::new().unwrap();
    output(&mut server, (8, 6), 1.0, (0, 0));
    let mut client = TestClient::connect(&mut server);
    let (_pointer, pointer) = pointer::bind(&mut client, &mut server);
    let (native, id, _first) = floating(&mut client, &mut server);
    server.pointer_motion((21.5, 31.5).into(), InputTime::now());
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::now());
    client.sync(&mut server);
    let serial = pointer::take(&pointer)
        .into_iter()
        .find_map(|event| match event {
            pointer::Event::Button(
                _,
                wayland_client::protocol::wl_pointer::ButtonState::Pressed,
                serial,
            ) => Some(serial),
            _ => None,
        })
        .unwrap();
    native.top.resize(
        client.probe.seat.as_ref().unwrap(),
        serial,
        xdg_toplevel::ResizeEdge::BottomRight,
    );
    client.sync(&mut server);
    assert!(server.state.interaction.is_some());
    native.top.set_maximized();
    client.sync(&mut server);
    assert!(server.state.interaction.is_none());
    let serial = latest(&native).0;
    let _max = commit(&native, &mut client, &mut server, serial, (8, 6));
    server.pointer_motion((1.5, 1.5).into(), InputTime::now());
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::now());
    client.sync(&mut server);
    let serial = pointer::take(&pointer)
        .into_iter()
        .rev()
        .find_map(|event| match event {
            pointer::Event::Button(
                _,
                wayland_client::protocol::wl_pointer::ButtonState::Pressed,
                serial,
            ) => Some(serial),
            _ => None,
        })
        .unwrap();
    native
        .top
        ._move(client.probe.seat.as_ref().unwrap(), serial);
    native.top.resize(
        client.probe.seat.as_ref().unwrap(),
        serial,
        xdg_toplevel::ResizeEdge::TopLeft,
    );
    native.top.set_min_size(5, 4);
    native.surface.commit();
    client.sync(&mut server);
    assert!(server.state.interaction.is_some());
    // A maximized move is admitted, but a click without motion keeps the mode.
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    assert!(server.state.interaction.is_none());
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Maximized);
    assert_eq!(server.window(&id).unwrap().location(), Some((0, 0).into()));
    native.top.unset_maximized();
    client.sync(&mut server);
    let (serial, size, _) = latest(&native);
    assert_eq!(size, (5, 4));
    let _restored = commit(&native, &mut client, &mut server, serial, size);
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((20, 30).into())
    );
}

#[test]
fn continuous_output_replacement_preserves_modes_and_pending_configure_ownership() {
    let mut server = WaylandServer::new().unwrap();
    output(&mut server, (8, 6), 1., (0, 0));
    let mut client = TestClient::connect(&mut server);
    let (native, id, _first) = floating(&mut client, &mut server);
    server.set_keyboard_focus(Some(&id));
    native.top.set_maximized();
    client.sync(&mut server);
    let _max = commit(&native, &mut client, &mut server, latest(&native).0, (8, 6));
    let configuration = server.output_configuration().unwrap();
    assert!(server.replace_output(
        &server.output_identity().unwrap(),
        OutputDescription::nested(),
        configuration
    ));
    client.sync(&mut server);
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Maximized);
    assert!(!server.window(&id).unwrap().is_changing_mode());
    assert_eq!(server.keyboard_focus(), Some(&id));

    native.top.set_fullscreen(None);
    client.sync(&mut server);
    let pending_full = latest(&native).0;
    assert!(server.replace_output(
        &server.output_identity().unwrap(),
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (18, 12).into(),
            refresh_millihertz: 0,
            scale: 1.5,
            location: (2, 4).into(),
        }
    ));
    let _old_full = commit(&native, &mut client, &mut server, pending_full, (4, 2));
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Fullscreen);
    let (serial, size, states) = latest(&native);
    assert_eq!(size, (12, 8));
    assert!(states.contains(&(xdg_toplevel::State::Fullscreen as u32)));
    let _new_full = commit(&native, &mut client, &mut server, serial, size);
    assert_eq!(server.window(&id).unwrap().location(), Some((2, 4).into()));
    native.top.unset_fullscreen();
    client.sync(&mut server);
    let (serial, size, states) = latest(&native);
    assert!(states.contains(&(xdg_toplevel::State::Maximized as u32)));
    let _new_max = commit(&native, &mut client, &mut server, serial, size);
    native.top.unset_maximized();
    client.sync(&mut server);
    let (serial, size, _) = latest(&native);
    assert_eq!(size, (4, 3));
    let _restored = commit(&native, &mut client, &mut server, serial, size);
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Normal);
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((20, 30).into())
    );
    assert_eq!(server.keyboard_focus(), Some(&id));
}

#[test]
fn fullscreen_transitions_morph_geometry_and_fade_backdrop_without_premature_occlusion() {
    use std::time::{Duration, Instant};

    let mut server = WaylandServer::new().unwrap();
    output(&mut server, (140, 100), 1., (0, 0));
    let mut client = TestClient::connect(&mut server);
    let below = Native::new(&client);
    let green = super::scene::solid(&client, (140, 100), 0xff00ff00);
    below.map(&mut client, &mut server, &green);
    let below_id = below.id(&server, &client);
    assert!(server.place_window(&below_id, (0, 0).into()));

    let native = Native::new(&client);
    let initial = native.initial(&mut client, &mut server);
    let _normal = commit(&native, &mut client, &mut server, initial, (46, 34));
    let id = native.id(&server, &client);
    assert!(server.place_window(&id, (32, 24).into()));
    server.raise_window(&id);
    server.enable_motion();

    let settle_init = Instant::now();
    server.advance_motion(settle_init);
    assert!(!server.advance_motion(settle_init + Duration::from_secs(2)));

    let visual = |server: &WaylandServer| {
        let window = server.window(&id).unwrap();
        Rectangle::new(
            window.displayed_location().unwrap(),
            window.displayed_size().unwrap(),
        )
    };
    let mut canvas = super::scene::Canvas::new((140, 100), (0, 0), 1.);
    let before = visual(&server);
    let normal_pixels = canvas.draw(&server).0;
    assert_eq!(normal_pixels[2 * 140 + 2], 0xff00ff00);

    native.top.set_fullscreen(None);
    client.sync(&mut server);
    let serial = latest(&native).0;
    let _fullscreen = commit(&native, &mut client, &mut server, serial, (100, 80));
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Fullscreen);
    assert_eq!(visual(&server), before);

    let start = Instant::now();
    assert!(server.advance_motion(start));
    assert!(server.advance_motion(start + Duration::from_millis(30)));
    let midway = visual(&server);
    assert!(midway.loc.x < before.loc.x && midway.loc.x > 20.);
    assert!(midway.size.w > before.size.w && midway.size.w < 100.);

    let (mid_pixels, changed) = canvas.draw(&server);
    assert!(changed);
    let edge_pixel = mid_pixels[2 * 140 + 2];
    let green_ch = (edge_pixel >> 8) & 0xff;
    assert!(
        green_ch > 0 && green_ch < 255,
        "fullscreen backdrop must fade over lower content without premature occlusion, got {edge_pixel:#010x}"
    );
    assert_eq!(edge_pixel & 0x00ff00ff, 0);

    assert!(!server.advance_motion(start + Duration::from_secs(2)));
    assert_eq!(
        visual(&server),
        Rectangle::new((20., 10.).into(), (100., 80.).into())
    );
    let settled_pixels = canvas.draw(&server).0;
    assert_eq!(settled_pixels[2 * 140 + 2], 0xff000000);

    native.top.unset_fullscreen();
    client.sync(&mut server);
    let (serial, size, _) = latest(&native);
    assert_eq!(size, (46, 34));
    let _restored = commit(&native, &mut client, &mut server, serial, size);
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Normal);
    let exit_start = visual(&server);
    assert_eq!(
        exit_start,
        Rectangle::new((20., 10.).into(), (100., 80.).into())
    );
    let restore = Instant::now();
    assert!(server.advance_motion(restore));
    assert!(server.advance_motion(restore + Duration::from_millis(30)));
    let exit_mid = visual(&server);
    assert!(exit_mid.size.w < 100. && exit_mid.size.w > 46.);
    assert!(!server.advance_motion(restore + Duration::from_secs(2)));
    assert_eq!(visual(&server), before);
    assert_eq!(canvas.draw(&server).0, normal_pixels);
}

#[test]
fn disabled_client_maximize_requests_ignore_toplevel_maximize_while_replying_and_allowing_owner_modes()
{
    let mut server = WaylandServer::new().unwrap();
    server.set_client_maximize_requests(false);
    output(&mut server, (120, 80), 1., (0, 0));
    let mut client = TestClient::connect(&mut server);

    // Pre-map client set_maximized is ignored without prematurely setting maximized mode.
    let native = Native::new(&client);
    native.top.set_maximized();
    let initial = native.initial(&mut client, &mut server);
    let (_, _, initial_states) = latest(&native);
    assert!(!initial_states.contains(&(xdg_toplevel::State::Maximized as u32)));
    let _normal = commit(&native, &mut client, &mut server, initial, (40, 30));
    let id = native.id(&server, &client);
    assert!(server.place_window(&id, (10, 10).into()));
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Normal);

    // Post-map client set_maximized still sends a configure reply without Maximized state.
    let count = native.events.lock().unwrap().serials.len();
    native.top.set_maximized();
    client.sync(&mut server);
    assert_eq!(native.events.lock().unwrap().serials.len(), count + 1);
    let (_, _, states) = latest(&native);
    assert!(!states.contains(&(xdg_toplevel::State::Maximized as u32)));
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Normal);

    // Owner mode toggle and client unset_maximized still work normally.
    assert!(server.change_window_mode(&id, crate::wayland::WindowModeAction::SetMaximized(true)));
    client.sync(&mut server);
    let (serial, size, states) = latest(&native);
    assert_eq!(size, (120, 80));
    assert!(states.contains(&(xdg_toplevel::State::Maximized as u32)));
    let _max = commit(&native, &mut client, &mut server, serial, size);
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Maximized);

    native.top.unset_maximized();
    client.sync(&mut server);
    let (serial, size, states) = latest(&native);
    assert_eq!(size, (40, 30));
    assert!(!states.contains(&(xdg_toplevel::State::Maximized as u32)));
    let _restored = commit(&native, &mut client, &mut server, serial, size);
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Normal);

    // Client fullscreen requests remain allowed even when client maximize is disabled.
    native.top.set_fullscreen(None);
    client.sync(&mut server);
    let (serial, size, states) = latest(&native);
    assert_eq!(size, (120, 80));
    assert!(states.contains(&(xdg_toplevel::State::Fullscreen as u32)));
    let _full = commit(&native, &mut client, &mut server, serial, size);
    assert_eq!(server.window(&id).unwrap().mode(), WindowMode::Fullscreen);
}
