use super::*;
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::Layer,
    zwlr_layer_surface_v1::{Anchor, KeyboardInteractivity},
};

struct SurfaceEvents;
impl Dispatch<wl_surface::WlSurface, SurfaceEvents> for Probe {
    fn event(
        _: &mut Self,
        _: &wl_surface::WlSurface,
        _: wl_surface::Event,
        _: &SurfaceEvents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
fn surface(client: &TestClient) -> wl_surface::WlSurface {
    client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&client.queue.handle(), SurfaceEvents)
}

fn region(client: &TestClient, hint: &effect::ExtBackgroundEffectSurfaceV1, size: (i32, i32)) {
    let region = client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_region(&client.queue.handle(), ());
    region.add(0, 0, size.0, size.1);
    hint.set_blur_region(Some(&region));
    region.destroy();
}

fn striped(client: &TestClient, size: (i32, i32), color: u32) -> TestBuffer {
    let buffer = client.buffer(size.0, size.1, wl_shm::Format::Xrgb8888);
    let pixels: Vec<_> = (0..size.0 * size.1)
        .map(|i| {
            if i % size.0 % 4 < 2 {
                color
            } else {
                0xff000000
            }
        })
        .collect();
    write_pixels(&buffer.file, 0, &pixels);
    buffer
}

fn glass(client: &TestClient, size: (i32, i32)) -> TestBuffer {
    let buffer = client.buffer(size.0, size.1, wl_shm::Format::Argb8888);
    write_pixels(
        &buffer.file,
        0,
        &vec![0x40000000; (size.0 * size.1) as usize],
    );
    buffer
}

fn output(server: &mut WaylandServer, size: (i32, i32), scale: f64) {
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: size.into(),
            scale,
            location: (0, 0).into(),
            refresh_millihertz: 0,
        },
    );
}

#[test]
#[ignore = "requires AFAR_BLUR_RENDER_NODE; real layer-shell subtree and offscreen GPU pixels"]
fn subsurface_blur_samples_its_parent_obeys_synchronized_commits_and_restacking() {
    let mut canvas = Canvas::new((96, 64), 1., Transform::Normal);
    let mut server = WaylandServer::new().unwrap();
    assert!(
        server
            .enable_background_blur(canvas.device.renderer())
            .unwrap()
    );
    output(&mut server, (96, 64), 1.);
    let mut shell = super::super::layer::Shell::new(&mut server);
    let globals = bind(&mut shell.client, &mut server);
    let desktop = Native::on_surface(&shell.client, surface(&shell.client));
    let blue = scene::solid(&shell.client, (96, 64), 0xff0000ff);
    desktop.map(&mut shell.client, &mut server, &blue);
    server.place_window(&desktop.id(&server, &shell.client), (0, 0).into());
    let panel = shell.layer(
        Layer::Overlay,
        (96, 64),
        Anchor::empty(),
        0,
        KeyboardInteractivity::None,
    );
    let _initial = panel.map(&mut shell, &mut server, (96, 64), 0xffffffff);
    let parent_image = striped(&shell.client, (96, 64), 0xffff0000);
    parent_image.attach(&panel.surface);
    panel.surface.commit();
    shell.client.sync(&mut server);
    let parent_pixels = canvas.draw(&server).0;
    let child = surface(&shell.client);
    let sub = shell.client.subsurface(&child, &panel.surface);
    sub.set_position(24, 16);
    child.set_buffer_scale(2);
    child.set_buffer_transform(ClientTransform::Flipped90);
    let viewport = shell
        .client
        .probe
        .viewporter
        .as_ref()
        .unwrap()
        .get_viewport(&child, &shell.client.queue.handle(), ());
    viewport.set_destination(32, 32);
    let image = glass(&shell.client, (20, 20));
    image.attach(&child);
    child.commit();
    panel.surface.commit();
    shell.client.sync(&mut server);
    let sharp = canvas.draw(&server).0;
    let hint = effect(&shell.client, &globals, &child);
    region(&shell.client, &hint, (32, 32));
    child.commit();
    shell.client.sync(&mut server);
    assert_eq!(
        canvas.draw(&server),
        (sharp.clone(), false),
        "synchronized blur escaped its parent's commit"
    );
    panel.surface.commit();
    shell.client.sync(&mut server);
    let (blurred, changed) = canvas.draw(&server);
    assert!(changed);
    let at = |pixels: &[u32], x: usize, y: usize| pixels[y * 96 + x];
    for x in 36..44 {
        let pixel = at(&blurred, x, 28);
        assert!(
            (40..150).contains(&(pixel >> 16 & 255)) && pixel & 0xffff == 0,
            "child sampled the desktop instead of the parent: {pixel:#x}"
        );
    }
    assert!(!canvas.submit(&server));
    sub.set_position(40, 16);
    shell.client.sync(&mut server);
    assert!(!canvas.submit(&server));
    panel.surface.commit();
    shell.client.sync(&mut server);
    let moved = canvas.draw(&server).0;
    assert_eq!(
        at(&moved, 28, 28),
        at(&parent_pixels, 28, 28),
        "moving a child left its old blur visible"
    );
    let hit = server.state.surface_under((48., 24.).into()).unwrap();
    assert_eq!(
        hit.surface.id(),
        shell.client.server_surface(&server, &child).id()
    );
    sub.place_below(&panel.surface);
    panel.surface.commit();
    shell.client.sync(&mut server);
    assert_eq!(
        canvas.draw(&server).0,
        parent_pixels,
        "child blur painted over its opaque parent after restacking below it"
    );
    sub.place_above(&panel.surface);
    sub.set_desync();
    panel.surface.commit();
    shell.client.sync(&mut server);
    canvas.submit(&server);
    hint.set_blur_region(None);
    child.commit();
    shell.client.sync(&mut server);
    let (desynchronized, changed) = canvas.draw(&server);
    assert!(changed, "desynchronized blur-only commit did not redraw");
    assert_eq!(at(&desynchronized, 48, 28) >> 16 & 255, 191);

    // The grandchild must sample the immediate green child, not the red root.
    viewport.destroy();
    child.set_buffer_scale(1);
    child.set_buffer_transform(ClientTransform::Normal);
    let green = striped(&shell.client, (32, 32), 0xff00ff00);
    green.attach(&child);
    child.commit();
    let grandchild = surface(&shell.client);
    let grand_sub = shell.client.subsurface(&grandchild, &child);
    grand_sub.set_position(8, 8);
    let grand_image = glass(&shell.client, (16, 16));
    grand_image.attach(&grandchild);
    let grand_hint = effect(&shell.client, &globals, &grandchild);
    region(&shell.client, &grand_hint, (16, 16));
    grandchild.commit();
    child.commit();
    shell.client.sync(&mut server);
    let nested = canvas.draw(&server).0;
    let pixel = at(&nested, 56, 32);
    assert!(
        (40..150).contains(&(pixel >> 8 & 255)) && pixel & 0xff00ff == 0,
        "nested blur lost its parent offsets or sampled the root: {pixel:#x}"
    );
    let start = Instant::now();
    for index in 0..32 {
        sub.set_position(40 + index % 2 * 4, 16);
        parent_image.attach(&panel.surface);
        panel.surface.commit();
        shell.client.sync(&mut server);
        assert!(canvas.submit(&server));
    }
    println!(
        "Nested surface workload: 32 synchronized moves, background updates and GPU completions in {:?}; no pixel readback in timed section",
        start.elapsed()
    );
    assert!(
        !canvas.submit(&server),
        "settled subtree blur kept redrawing"
    );
    grandchild.attach(None, 0, 0);
    grandchild.commit();
    child.commit();
    shell.client.sync(&mut server);
    assert_eq!(canvas.draw(&server).0[32 * 96 + 56], 0xff00ff00);
    grand_hint.destroy();
    grand_sub.destroy();
    grandchild.destroy();
    child.attach(None, 0, 0);
    child.commit();
    shell.client.sync(&mut server);
    assert_eq!(
        canvas.draw(&server).0,
        parent_pixels,
        "unmapped child retained its effect"
    );
    panel.surface.attach(None, 0, 0);
    panel.surface.commit();
    shell.client.sync(&mut server);
    assert!(
        canvas
            .draw(&server)
            .0
            .iter()
            .all(|pixel| *pixel == 0xff0000ff)
    );
    assert!(!canvas.submit(&server));
}

fn pixel_at(
    pixels: &[u32],
    point: smithay::utils::Point<f64, smithay::utils::Logical>,
    transform: Transform,
) -> u32 {
    let size = Size::<f64, Physical>::from((144., 96.));
    let point = transform
        .invert()
        .transform_point_in(point.to_physical(1.5), &size);
    let width = transform.transform_size(size).w as usize;
    pixels[point.y.floor() as usize * width + point.x.floor() as usize]
}

#[test]
#[ignore = "requires AFAR_BLUR_RENDER_NODE; grouped opening and closing with nested GPU blur"]
fn subsurface_blur_survives_group_opacity_background_changes_and_closing() {
    for transform in [Transform::Normal, Transform::Flipped180, Transform::_90] {
        let mut canvas = Canvas::new((144, 96), 1.5, transform);
        let mut server = WaylandServer::new().unwrap();
        server.enable_session_lock();
        assert!(
            server
                .enable_background_blur(canvas.device.renderer())
                .unwrap()
        );
        output(&mut server, (144, 96), 1.5);
        let mut client = TestClient::connect(&mut server);
        let globals = bind(&mut client, &mut server);
        let desktop = Native::new(&client);
        let blue = client.buffer(96, 64, wl_shm::Format::Xrgb8888);
        let wallpaper: Vec<_> = (0..96 * 64)
            .map(|i| if i / 96 < 32 { 0xff0000ff } else { 0xff00ff00 })
            .collect();
        write_pixels(&blue.file, 0, &wallpaper);
        desktop.map(&mut client, &mut server, &blue);
        server.place_window(&desktop.id(&server, &client), (0, 0).into());
        canvas.submit(&server);
        server.enable_motion();
        let root = Native::new(&client);
        let red = scene::solid(&client, (64, 40), 0xffff0000);
        root.map(&mut client, &mut server, &red);
        let id = root.id(&server, &client);
        let child = client.create_surface();
        let sub = client.subsurface(&child, &root.surface);
        sub.set_position(16, 4);
        let image = glass(&client, (32, 24));
        image.attach(&child);
        let hint = effect(&client, &globals, &child);
        region(&client, &hint, (32, 24));
        child.commit();
        root.surface.commit();
        client.sync(&mut server);
        server.place_window(&id, (16, 8).into());
        let start = Instant::now();
        server.advance_motion(start);
        canvas.submit(&server);
        server.advance_motion(start + Duration::from_millis(60));
        let window = server.window(&id).unwrap();
        let opacity = window.visual.opacity();
        assert!((0.1..0.9).contains(&opacity));
        let probe = window.surface_origin()
            + smithay::utils::Point::from((32., 16.)).upscale(window.content_scale());
        let check = |pixel: u32, expected: [f32; 3]| {
            for (shift, expected) in [16, 8, 0].into_iter().zip(expected) {
                let actual = (pixel >> shift & 255) as f32;
                assert!(
                    (actual - expected).abs() <= 3.,
                    "grouped blur opacity or orientation failed for {transform:?}: pixel={pixel:#x}, expected={expected}, channel={shift}"
                );
            }
        };
        let opened = canvas.draw(&server).0;
        check(
            pixel_at(&opened, probe, transform),
            [191. * opacity, 0., 255. * (1. - opacity)],
        );
        let translucent = client.buffer(64, 40, wl_shm::Format::Argb8888);
        write_pixels(&translucent.file, 0, &vec![0x80800000; 64 * 40]);
        translucent.attach(&root.surface);
        root.surface.commit();
        client.sync(&mut server);
        let translucent_pixels = canvas.draw(&server).0;
        check(
            pixel_at(&translucent_pixels, probe, transform),
            [96. * opacity, 0., 95. * opacity + 255. * (1. - opacity)],
        );
        let yellow = scene::solid(&client, (96, 64), 0xffffff00);
        yellow.attach(&desktop.surface);
        desktop.surface.commit();
        client.sync(&mut server);
        let changed_background = canvas.draw(&server).0;
        check(
            pixel_at(&changed_background, probe, transform),
            [
                191. * opacity + 255. * (1. - opacity),
                95. * opacity + 255. * (1. - opacity),
                0.,
            ],
        );
        let stripes = striped(&client, (64, 40), 0x0000ff00);
        stripes.attach(&root.surface);
        root.surface.commit();
        client.sync(&mut server);
        let filtered = canvas.draw(&server).0;
        assert!(
            ((pixel_at(&filtered, probe, transform) >> 16 & 255) as f32 - 255. * (1. - opacity))
                .abs()
                <= 3.,
            "ARGB to XRGB transition retained alpha from the previous format"
        );
        sub.set_desync();
        hint.set_blur_region(None);
        child.commit();
        client.sync(&mut server);
        let (unfiltered, changed) = canvas.draw(&server);
        assert!(
            changed && unfiltered != filtered,
            "blur-only child commit did not rebuild the animated picture"
        );
        region(&client, &hint, (32, 24));
        child.commit();
        client.sync(&mut server);
        assert_eq!(canvas.draw(&server).0, filtered);
        assert!(!canvas.submit(&server));
        server.advance_motion(start + Duration::from_secs(2));
        let settled = canvas.draw(&server).0;
        assert!(!canvas.submit(&server));
        root.surface.attach(None, 0, 0);
        root.surface.commit();
        client.sync(&mut server);
        hint.destroy();
        sub.destroy();
        child.destroy();
        root.top.destroy();
        root.xdg.destroy();
        root.surface.destroy();
        client.sync(&mut server);
        let closing = canvas.draw(&server).0;
        assert!(
            settled
                .iter()
                .zip(&closing)
                .all(|(a, b)| [0, 8, 16]
                    .into_iter()
                    .all(
                        |shift| ((*a >> shift & 255) as i32 - (*b >> shift & 255) as i32).abs()
                            <= 3
                    )),
            "closing dropped the live subtree blur for {transform:?}"
        );
        let now = start + Duration::from_secs(3);
        server.advance_motion(now);
        server.advance_motion(now + Duration::from_millis(80));
        canvas.submit(&server);
        if transform == Transform::Normal {
            let mut lock = super::super::session_lock::Locker::new(&mut server);
            assert!(
                canvas
                    .draw(&server)
                    .0
                    .iter()
                    .all(|pixel| *pixel == 0xff000000),
                "closing blur leaked while the lock was establishing"
            );
            lock.map(&mut server);
            lock.confirm(&mut server);
            assert!(
                canvas
                    .draw(&server)
                    .0
                    .iter()
                    .all(|pixel| *pixel == 0xff00ff00),
                "closing blur leaked into the protected scene"
            );
            lock.unlock(&mut server);
        } else {
            server.suspend_background_blur();
            client.sync(&mut server);
            canvas.submit(&server);
            server.advance_motion(now + Duration::from_secs(2));
        }
        assert!(server.state.closing.is_empty());
        assert!(
            canvas
                .draw(&server)
                .0
                .iter()
                .all(|pixel| *pixel == 0xffffff00)
        );
        client.sync(&mut server);
        assert_eq!(
            image.releases(),
            1,
            "closing picture retained its child's buffer"
        );
        assert!(!canvas.submit(&server));
    }
}
