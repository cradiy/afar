use super::*;
use smithay::output::WeakOutput;
use std::sync::atomic::Ordering;

fn head(server: &mut WaylandServer, name: &str, x: i32) -> WeakOutput {
    // Exercise core output ownership while desktop backend admission remains single-output.
    let configuration = OutputConfiguration {
        transform: smithay::utils::Transform::Normal,
        size: (8, 4).into(),
        refresh_millihertz: 0,
        scale: 1.,
        location: (x, 0).into(),
    };
    let output = server.install_output(
        OutputDescription {
            name: name.into(),
            ..OutputDescription::nested()
        },
        configuration,
        crate::wayland::output_scale::Scaling::new(1.),
        crate::wayland::output_power::OutputPower::new(false),
    );
    server.state.refresh_output_configuration();
    output.downgrade()
}

#[test]
fn lock_input_and_rejected_desktop_focus_preserve_the_pre_lock_operation_head() {
    let mut server = server();
    let first = server.output_identity().unwrap();
    let (_left_client, _left, _left_buffer, left_id) = app(&mut server);
    let second = head(&mut server, "DP-1", 8);
    server.select_output(&second);
    let (_right_client, _right, _right_buffer, right_id) = app(&mut server);
    server.place_window(&right_id, (8, 0).into());
    server.set_keyboard_focus(Some(&left_id));
    assert_eq!(server.output_identity(), Some(first.clone()));
    let mut locker = Locker::new(&mut server);
    locker.map(&mut server);
    let _first_image = image(&mut locker, &mut server, 0, 0xff0000ff);
    for identity in [&first, &second] {
        let frame = server.capture_lock_frame(identity).unwrap();
        server.present_lock_frame(frame);
    }
    locker.client.sync(&mut server);
    assert_eq!(locker.log.lock().unwrap().locked, 1);
    server.pointer_motion((8.5, 0.5).into(), InputTime::now());
    server.pointer_button(
        272,
        smithay::backend::input::ButtonState::Pressed,
        InputTime::now(),
    );
    server.pointer_button(
        272,
        smithay::backend::input::ButtonState::Released,
        InputTime::now(),
    );
    assert!(!server.set_keyboard_focus(Some(&right_id)));
    assert_eq!(server.output_identity(), Some(first.clone()));
    locker.unlock(&mut server);
    assert!(!server.session_locked());
    assert_eq!(server.output_identity(), Some(first));
}

struct Image {
    surface: wl_surface::WlSurface,
    _role: lock_surface::ExtSessionLockSurfaceV1,
    _buffer: TestBuffer,
}

fn image(locker: &mut Locker, server: &mut WaylandServer, index: usize, color: u32) -> Image {
    let log = Log::default();
    let qh = locker.client.queue.handle();
    let surface = locker
        .client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, log.clone());
    let role = locker.lock.get_lock_surface(
        &surface,
        &locker.globals.lock().unwrap().outputs[index],
        &qh,
        log.clone(),
    );
    locker.client.sync(server);
    let (serial, width, height) = *log.lock().unwrap().configures.last().unwrap();
    let buffer = locker
        .client
        .buffer(width as i32, height as i32, wl_shm::Format::Xrgb8888);
    write_pixels(&buffer.file, 0, &vec![color; (width * height) as usize]);
    role.ack_configure(serial);
    buffer.attach(&surface);
    surface.commit();
    locker.client.sync(server);
    Image {
        surface,
        _role: role,
        _buffer: buffer,
    }
}

#[test]
fn all_heads_must_present_before_lock_surfaces_and_callbacks_become_visible() {
    let mut server = server();
    let first = server.output_identity().unwrap();
    let second = head(&mut server, "DP-1", 8);
    let (_app, _native, _buffer, ordinary) = app(&mut server);
    let mut locker = Locker::new(&mut server);
    locker.map(&mut server);
    let first_image = image(&mut locker, &mut server, 0, 0xff0000ff);
    let mut canvas = Canvas::new((16, 4), (0, 0), 1.);
    let first_frame = server.capture_lock_frame(&first).unwrap();
    let second_frame = server.capture_lock_frame(&second).unwrap();
    let duplicate = server.capture_lock_frame(&second).unwrap();
    server.present_lock_frame(second_frame);
    server.present_lock_frame(duplicate);
    locker.client.sync(&mut server);
    assert_eq!(locker.log.lock().unwrap().locked, 0);
    assert_eq!(canvas.draw(&server).0, [0xff000000; 64]);
    server.present_lock_frame(first_frame);
    locker.client.sync(&mut server);
    assert_eq!(locker.log.lock().unwrap().locked, 1);
    for row in canvas.draw(&server).0.as_chunks::<16>().0 {
        assert_eq!(row[..8], [0xff0000ff; 8]);
        assert_eq!(row[8..], [0xff00ff00; 8]);
    }

    let first_done = Arc::new(AtomicBool::new(false));
    let second_done = Arc::new(AtomicBool::new(false));
    first_image
        .surface
        .frame(&locker.client.queue.handle(), first_done.clone());
    first_image.surface.commit();
    locker
        .surface
        .frame(&locker.client.queue.handle(), second_done.clone());
    locker.surface.commit();
    locker.client.sync(&mut server);
    canvas.draw_frame(&mut server);
    locker.client.sync(&mut server);
    assert!(first_done.load(Ordering::SeqCst));
    assert!(second_done.load(Ordering::SeqCst));
    for (identity, surface) in [(&first, &first_image.surface), (&second, &locker.surface)] {
        server.state.outputs.focus(identity);
        locker.client.sync(&mut server);
        assert_eq!(
            server
                .state
                .keyboard
                .current_focus()
                .unwrap()
                .id()
                .protocol_id(),
            surface.id().protocol_id()
        );
    }
    locker.client.disconnect(&mut server);
    assert!(server.session_locked());
    assert!(!server.set_keyboard_focus(Some(&ordinary)));
    assert_eq!(canvas.draw(&server).0, [0xff000000; 64]);
}

#[test]
fn stale_frames_cannot_complete_a_lock_across_suspend_reconfiguration_and_hotplug() {
    let mut server = server();
    let first = server.output_identity().unwrap();
    let second = head(&mut server, "DP-1", 8);
    let mut locker = Locker::new(&mut server);
    locker.map(&mut server);
    let old_first = server.capture_lock_frame(&first).unwrap();
    let old_second = server.capture_lock_frame(&second).unwrap();
    server.set_input_active(false);
    server.set_input_active(true);
    server.present_lock_frame(old_first);
    server.present_lock_frame(old_second);
    locker.client.sync(&mut server);
    assert_eq!(locker.log.lock().unwrap().locked, 0);
    let first_frame = server.capture_lock_frame(&first).unwrap();
    server.present_lock_frame(first_frame);
    let stale = server.capture_lock_frame(&second).unwrap();
    let configuration = server.state.outputs.get(&second).unwrap().configuration;
    server.state.configure_output_effective(
        &second,
        OutputConfiguration {
            size: (10, 4).into(),
            ..configuration
        },
    );
    server
        .state
        .configure_output_effective(&second, configuration);
    server.present_lock_frame(stale);
    let third = head(&mut server, "DP-2", 16);
    let second_frame = server.capture_lock_frame(&second).unwrap();
    server.present_lock_frame(second_frame);
    locker.client.sync(&mut server);
    assert_eq!(locker.log.lock().unwrap().locked, 0);
    server.confirm_cleared_output_lock(&third);
    locker.client.sync(&mut server);
    assert_eq!(locker.log.lock().unwrap().locked, 1);

    let fourth = head(&mut server, "DP-3", 24);
    locker.client.sync(&mut server);
    let mut canvas = Canvas::new((32, 4), (0, 0), 1.);
    for row in canvas.draw(&server).0.as_chunks::<32>().0 {
        assert_eq!(row[24..], [0xff000000; 8]);
    }
    let _fourth_image = image(&mut locker, &mut server, 3, 0xff0000ff);
    for row in canvas.draw(&server).0.as_chunks::<32>().0 {
        assert_eq!(row[24..], [0xff0000ff; 8]);
    }
    let fourth_frame = server.capture_lock_frame(&fourth).unwrap();
    server.present_lock_frame(fourth_frame);
    locker.client.sync(&mut server);
    assert_eq!(locker.log.lock().unwrap().locked, 1);
}

#[test]
fn logical_removal_waits_for_backend_retirement_and_reused_names_require_fresh_protection() {
    let mut server = server();
    let first = server.output_identity().unwrap();
    let second = head(&mut server, "DP-1", 8);
    let mut locker = Locker::new(&mut server);
    let first_frame = server.capture_lock_frame(&first).unwrap();
    let stale = server.capture_lock_frame(&second).unwrap();
    server.present_lock_frame(first_frame);
    server.state.outputs.focus(&second);
    server.remove_output(&server.output_identity().unwrap());
    server.present_lock_frame(stale);
    locker.client.sync(&mut server);
    assert_eq!(locker.log.lock().unwrap().locked, 0);
    server.confirm_removed_output_lock(&second);
    locker.client.sync(&mut server);
    assert_eq!(locker.log.lock().unwrap().locked, 1);
    let replacement = head(&mut server, "DP-1", 8);
    server.confirm_removed_output_lock(&second);
    server.confirm_cleared_output_lock(&second);
    assert!(server.capture_lock_frame(&replacement).is_some());
    let mut canvas = Canvas::new((16, 4), (0, 0), 1.);
    assert_eq!(canvas.draw(&server).0, [0xff000000; 64]);
}

#[test]
fn a_lock_requested_after_logical_removal_still_waits_for_the_retiring_head() {
    let mut server = server();
    let first = server.output_identity().unwrap();
    let second = head(&mut server, "DP-1", 8);
    server.state.outputs.focus(&second);
    server.remove_output(&server.output_identity().unwrap());
    let mut locker = Locker::new(&mut server);
    let frame = server.capture_lock_frame(&first).unwrap();
    server.present_lock_frame(frame);
    locker.client.sync(&mut server);
    assert_eq!(locker.log.lock().unwrap().locked, 0);
    server.confirm_removed_output_lock(&second);
    locker.client.sync(&mut server);
    assert_eq!(locker.log.lock().unwrap().locked, 1);
    locker.unlock(&mut server);
    let mut next = Locker::new(&mut server);
    next.confirm(&mut server);
    assert_eq!(next.log.lock().unwrap().locked, 1);
}
