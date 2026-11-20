use super::scene::{Canvas, solid};
use super::*;
use crate::wayland::{Appearance, OutputConfiguration, OutputDescription};

fn configuration(scale: f64) -> OutputConfiguration {
    OutputConfiguration {
        transform: smithay::utils::Transform::Normal,
        size: (100, 60).into(),
        location: (100, 50).into(),
        scale,
        refresh_millihertz: 60_000,
    }
}

#[test]
fn system_bell_respects_window_stacking_and_input_and_coalesces_until_the_pulse_expires() {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(OutputDescription::nested(), configuration(1.));
    server.set_appearance(Appearance {
        corner_radius: 6,
        ..Appearance::default()
    });
    let mut client = TestClient::connect(&mut server);
    let below = Native::new(&client);
    let above = Native::new(&client);
    let red = solid(&client, (40, 30), 0xffff0000);
    let green = solid(&client, (30, 30), 0xff00ff00);
    below.map(&mut client, &mut server, &red);
    let below_id = below.id(&server, &client);
    server.place_window(&below_id, (110, 60).into());
    above.map(&mut client, &mut server, &green);
    let above_id = above.id(&server, &client);
    server.place_window(&above_id, (140, 60).into());
    server.set_keyboard_focus(Some(&above_id));
    let mut canvas = Canvas::new((100, 60), (100, 50), 1.);
    let baseline = canvas.draw(&server).0;
    assert!(!canvas.draw(&server).1);
    let bell = client.probe.system_bell.as_ref().unwrap().clone();
    bell.ring(Some(&below.surface));
    client.sync(&mut server);
    let now = Instant::now();
    let (pixels, changed) = canvas.draw(&server);
    assert!(changed);
    let at = |pixels: &[u32], x: usize, y: usize| pixels[y * 100 + x];
    assert_ne!(at(&pixels, 11, 25), at(&baseline, 11, 25));
    assert_eq!(at(&pixels, 20, 25), 0xffff0000, "window contents changed");
    assert_eq!(
        at(&pixels, 46, 11),
        0xff00ff00,
        "bell covered a higher window"
    );
    assert_eq!(
        at(&pixels, 10, 10),
        0xff000000,
        "bell filled a rounded corner"
    );
    assert_eq!(server.keyboard_focus(), Some(&above_id));
    assert_eq!(
        server.window_under((111., 75.).into()).unwrap().window,
        below_id
    );
    let sizes = below.events.lock().unwrap().sizes.len();
    assert!(server.advance_motion(now + Duration::from_millis(90)));
    let faded = canvas.draw(&server).0;
    assert_ne!(at(&faded, 11, 25), at(&pixels, 11, 25));
    server.take_output_update();
    for _ in 0..64 {
        bell.ring(Some(&below.surface));
    }
    client.sync(&mut server);
    assert!(
        !server.take_output_update(),
        "coalesced bells scheduled more work"
    );
    assert!(
        !canvas.draw(&server).1,
        "coalesced bells restarted the pulse"
    );
    bell.destroy();
    client.sync(&mut server);
    assert!(!server.advance_motion(now + Duration::from_millis(200)));
    assert_eq!(
        canvas.draw(&server).0,
        baseline,
        "old pulse pixels remained"
    );
    assert!(
        !canvas.draw(&server).1,
        "expired bells kept damaging idle frames"
    );
    assert_eq!(below.events.lock().unwrap().sizes.len(), sizes);
}

#[test]
fn system_bell_without_a_window_stays_inside_translated_fractionally_scaled_output_edges() {
    for scale in [1., 1.5] {
        let mut server = WaylandServer::new().unwrap();
        server.publish_output(OutputDescription::nested(), configuration(scale));
        let mut client = TestClient::connect(&mut server);
        let native = Native::new(&client);
        let red = solid(&client, (100, 60), 0xffff0000);
        native.map(&mut client, &mut server, &red);
        server.place_window(&native.id(&server, &client), (100, 50).into());
        let mut canvas = Canvas::new((100, 60), (100, 50), scale);
        let baseline = canvas.draw(&server).0;
        client.probe.system_bell.as_ref().unwrap().ring(None);
        client.sync(&mut server);
        let (pixels, changed) = canvas.draw(&server);
        assert!(changed);
        for index in [30 * 100 + 1, 30 * 100 + 98, 100 + 50, 58 * 100 + 50] {
            assert_ne!(
                pixels[index], baseline[index],
                "missing output edge at scale {scale}"
            );
        }
        assert_eq!(pixels[30 * 100 + 50], baseline[30 * 100 + 50]);
        assert!(!server.advance_motion(Instant::now() + Duration::from_secs(1)));
        assert_eq!(canvas.draw(&server).0, baseline);
        assert!(!canvas.draw(&server).1);
    }
}

#[test]
fn system_bell_retires_invalid_targets_and_never_replays_across_lock_suspend_or_output_loss() {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(OutputDescription::nested(), configuration(1.));
    server.enable_session_lock();
    let mut client = TestClient::connect(&mut server);
    let native = Native::new(&client);
    let red = solid(&client, (40, 30), 0xffff0000);
    native.map(&mut client, &mut server, &red);
    server.place_window(&native.id(&server, &client), (110, 60).into());
    let bell = client.probe.system_bell.as_ref().unwrap().clone();
    let unassigned = client.create_surface();
    server.take_output_update();
    bell.ring(Some(&unassigned));
    client.sync(&mut server);
    assert!(
        !server.take_output_update(),
        "a surface without a toplevel rang the bell"
    );
    bell.ring(Some(&native.surface));
    client.sync(&mut server);
    assert!(server.state.bell.active());
    native.surface.attach(None, 0, 0);
    native.surface.commit();
    client.sync(&mut server);
    assert!(
        !server.state.bell.active(),
        "unmapped target retained its pulse"
    );
    bell.ring(Some(&native.surface));
    client.sync(&mut server);
    assert!(!server.advance_motion(Instant::now()));
    native.map(&mut client, &mut server, &red);
    let id = native.id(&server, &client);
    server.place_window(&id, (110, 60).into());
    assert!(
        !server.advance_motion(Instant::now()),
        "remapping replayed an old pulse"
    );
    bell.ring(Some(&native.surface));
    client.sync(&mut server);
    assert!(server.state.bell.active());
    assert!(server.set_window_minimized(&id, true));
    server.flush().unwrap();
    assert!(
        !server.advance_motion(Instant::now()),
        "minimizing kept a pulse alive"
    );
    bell.ring(Some(&native.surface));
    client.sync(&mut server);
    assert!(!server.state.bell.active());
    assert!(server.set_window_minimized(&id, false));
    bell.ring(None);
    client.sync(&mut server);
    let mut locker = session_lock::Locker::new(&mut server);
    locker.map(&mut server);
    let mut canvas = Canvas::new((100, 60), (100, 50), 1.);
    let protected = canvas.draw(&server).0;
    bell.ring(None);
    bell.ring(Some(&native.surface));
    client.sync(&mut server);
    assert!(!server.advance_motion(Instant::now()));
    assert_eq!(
        canvas.draw(&server).0,
        protected,
        "normal client painted over lock content"
    );
    locker.confirm(&mut server);
    locker.unlock(&mut server);
    assert!(
        !server.advance_motion(Instant::now()),
        "unlock replayed a blocked pulse"
    );
    bell.ring(None);
    client.sync(&mut server);
    server.set_rendering_active(false);
    bell.ring(None);
    client.sync(&mut server);
    server.set_rendering_active(true);
    assert!(
        !server.advance_motion(Instant::now()),
        "resume replayed a stale pulse"
    );
    bell.ring(None);
    client.sync(&mut server);
    assert!(server.remove_output(&server.output_identity().unwrap()));
    bell.ring(None);
    client.sync(&mut server);
    server.publish_output(OutputDescription::nested(), configuration(1.));
    assert!(
        !server.advance_motion(Instant::now()),
        "new output replayed a stale pulse"
    );
    bell.ring(Some(&native.surface));
    client.sync(&mut server);
    native.destroy();
    client.sync(&mut server);
    assert!(
        !server.advance_motion(Instant::now()),
        "destroyed window retained its pulse"
    );
}

#[test]
#[ignore = "requires AFAR_BLUR_RENDER_NODE; real offscreen GLES pixels and damage without a host window"]
fn gpu_system_bell_renders_with_decorations_disabled_and_erases_its_last_frame() {
    let mut canvas = super::background::Canvas::new((100, 60), 1.5, Transform::Normal);
    let mut server = WaylandServer::new().unwrap();
    let mut output = configuration(1.5);
    output.location = (0, 0).into();
    server.publish_output(OutputDescription::nested(), output);
    let mut client = TestClient::connect(&mut server);
    let native = Native::new(&client);
    let red = solid(&client, (80, 60), 0xffff0000);
    native.map(&mut client, &mut server, &red);
    server.place_window(&native.id(&server, &client), (0, 0).into());
    let baseline = canvas.draw(&server).0;
    assert!(!canvas.draw(&server).1);
    for surface in [Some(&native.surface), None] {
        client.probe.system_bell.as_ref().unwrap().ring(surface);
        client.sync(&mut server);
        let now = Instant::now();
        let (pixels, changed) = canvas.draw(&server);
        assert!(changed);
        assert_ne!(pixels[30 * 100 + 1], baseline[30 * 100 + 1]);
        assert_eq!(pixels[30 * 100 + 50], baseline[30 * 100 + 50]);
        assert!(
            !canvas.draw(&server).1,
            "unchanged pulse damaged another frame"
        );
        assert!(server.advance_motion(now + Duration::from_millis(80)));
        let faded = canvas.draw(&server).0;
        assert_ne!(faded[30 * 100 + 1], pixels[30 * 100 + 1]);
        assert!(!server.advance_motion(now + Duration::from_secs(1)));
        assert_eq!(
            canvas.draw(&server).0,
            baseline,
            "GLES retained old pulse pixels"
        );
        assert!(!canvas.draw(&server).1, "expired pulse kept GLES rendering");
    }
}
