use super::*;
use crate::wayland::background::AfarBackdropSurfaceCachedState;
use afar_protocols::afar_backdrop::client::{
    afar_backdrop_manager_v1::{self as afar_mgr, AfarBackdropManagerV1},
    afar_backdrop_region_v1::{self as afar_reg, AfarBackdropRegionV1},
    afar_backdrop_surface_v1::{self as afar_surf, AfarBackdropSurfaceV1},
};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::Layer,
    zwlr_layer_surface_v1::{Anchor, KeyboardInteractivity},
};

#[derive(Default)]
struct AfarBackdropGlobals {
    manager: Option<AfarBackdropManagerV1>,
    capabilities: Vec<afar_mgr::Capability>,
}
type AfarRegistry = Arc<Mutex<AfarBackdropGlobals>>;

impl Dispatch<wl_registry::WlRegistry, AfarRegistry> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        globals: &AfarRegistry,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "afar_backdrop_manager_v1"
        {
            assert_eq!(version, 1);
            globals.lock().unwrap().manager = Some(registry.bind(name, 1, qh, globals.clone()));
        }
    }
}

impl Dispatch<AfarBackdropManagerV1, AfarRegistry> for Probe {
    fn event(
        _: &mut Self,
        _: &AfarBackdropManagerV1,
        event: afar_mgr::Event,
        globals: &AfarRegistry,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let afar_mgr::Event::Capabilities { flags } = event {
            globals
                .lock()
                .unwrap()
                .capabilities
                .push(flags.into_result().unwrap());
        }
    }
}

delegate_noop!(Probe: AfarBackdropRegionV1);
delegate_noop!(Probe: AfarBackdropSurfaceV1);

fn bind_afar(client: &mut TestClient, server: &mut WaylandServer) -> AfarRegistry {
    let globals = AfarRegistry::default();
    client
        .connection
        .display()
        .get_registry(&client.queue.handle(), globals.clone());
    client.sync(server);
    client.sync(server);
    globals
}

fn afar_manager(globals: &AfarRegistry) -> AfarBackdropManagerV1 {
    globals.lock().unwrap().manager.clone().unwrap()
}

fn expect_protocol_error(
    client: &mut TestClient,
    server: &mut WaylandServer,
) -> wayland_client::backend::protocol::ProtocolError {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    use std::time::Duration;

    client.connection.flush().unwrap();
    server.dispatch().unwrap();
    let read = client.queue.prepare_read().unwrap();
    let fd = read.connection_fd();
    assert_eq!(
        poll(
            &mut [PollFd::new(&fd, PollFlags::IN)],
            Some(&Timespec::try_from(Duration::from_secs(2)).unwrap()),
        )
        .unwrap(),
        1
    );
    assert!(read.read().is_err());
    client.connection.protocol_error().unwrap()
}

fn rounded_wl_region(
    client: &TestClient,
    pills: &[((i32, i32), (i32, i32), f64)],
) -> wayland_client::protocol::wl_region::WlRegion {
    let region = client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_region(&client.queue.handle(), ());
    for &((ox, oy), (w, h), radius) in pills {
        let r = radius.clamp(0., f64::from(w.min(h)) / 2.);
        let mut y = 0;
        while y < h {
            let nearest = f64::from(y.min(h - y - 1));
            let inset = if nearest < r {
                let dy = r - nearest - 0.5;
                (r - (r * r - dy * dy).max(0.).sqrt()).ceil() as i32
            } else {
                0
            };
            let sw = w - inset * 2;
            let mut run = 1;
            while y + run < h {
                let next_nearest = f64::from((y + run).min(h - (y + run) - 1));
                let next_inset = if next_nearest < r {
                    let dy = r - next_nearest - 0.5;
                    (r - (r * r - dy * dy).max(0.).sqrt()).ceil() as i32
                } else {
                    0
                };
                if next_inset == inset {
                    run += 1;
                } else {
                    break;
                }
            }
            if sw > 0 {
                region.add(ox + inset, oy + y, sw, run);
            }
            y += run;
        }
    }
    region
}

#[test]
fn afar_backdrop_double_buffering_value_snapshot_and_clamping() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    assert!(
        bind_afar(&mut client, &mut server)
            .lock()
            .unwrap()
            .manager
            .is_none(),
        "afar_backdrop_manager_v1 should not be advertised before initialization"
    );

    server.initialize_background_effects();
    let globals = bind_afar(&mut client, &mut server);
    assert_eq!(
        globals.lock().unwrap().capabilities,
        [afar_mgr::Capability::empty()]
    );

    let parent = client.create_surface();
    let child = client.create_surface();
    let _sub = client.subsurface(&child, &parent);
    let image = scene::solid(&client, (200, 60), 0x40000000);
    image.attach(&parent);
    image.attach(&child);
    child.commit();
    parent.commit();
    client.sync(&mut server);

    let mgr = afar_manager(&globals);
    let backdrop = mgr.get_backdrop(&child, &client.queue.handle(), ());
    let reg = mgr.create_region(&client.queue.handle(), ());
    reg.set_corner_radius(16.0, 16.0, 8.0, 8.0);
    reg.set_corner_exponent(12.0); // clamped to 8.0
    reg.set_blur(120.0, 0.85, 0.1); // radius clamped to 48.0
    reg.set_refraction(120.0, 90.0, afar_reg::BevelProfile::Spherical, 10.0); // clamped to 64, 32, 4.0
    reg.set_dispersion(20.0); // clamped to 8.0
    reg.set_color_adjust(5.0, 0.25, 4.0); // saturation/contrast clamped to 2.5
    reg.set_tint(0.1, 0.2, 0.3, 0.4);
    reg.set_specular(0.5, 0.4, 80.0, -90.0); // rim_width clamped to 32.0, angle normalized to 270.0
    reg.set_noise(0.15);

    // Reuse one descriptor for two pills (value-copy snapshot on add_region).
    reg.set_rect(4.0, 6.0, 80.0, 32.0);
    backdrop.add_region(&reg);
    reg.set_rect(100.0, 6.0, 92.0, 32.0);
    backdrop.add_region(&reg);
    reg.set_rect(500.0, 500.0, 10.0, 10.0); // mutation after add_region must not leak
    reg.destroy();

    let native_child = client.server_surface(&server, &child);
    let current = || {
        with_states(&native_child, |states| {
            states
                .cached_state
                .get::<AfarBackdropSurfaceCachedState>()
                .current()
                .regions
                .clone()
        })
    };

    client.sync(&mut server);
    assert!(current().is_empty(), "uncommitted regions became visible");
    child.commit();
    client.sync(&mut server);
    assert!(
        current().is_empty(),
        "synchronized subsurface backdrop escaped before parent commit"
    );
    parent.commit();
    client.sync(&mut server);

    let committed = current();
    assert_eq!(committed.len(), 2);
    assert_eq!(committed[0].rect, Rectangle::new((4.0, 6.0).into(), (80.0, 32.0).into()));
    assert_eq!(committed[1].rect, Rectangle::new((100.0, 6.0).into(), (92.0, 32.0).into()));
    let approx = |a: f32, b: f32| (a - b).abs() <= 0.005;
    let m = committed[0].material;
    assert_eq!(m.corner_radii, [16.0, 16.0, 8.0, 8.0]);
    assert_eq!(m.corner_exponent, 8.0);
    assert_eq!(m.blur_radius, 48.0);
    assert!(approx(m.frost, 0.85), "frost={}", m.frost);
    assert!(approx(m.edge_frost, 0.1), "edge_frost={}", m.edge_frost);
    assert_eq!(m.bevel_width, 64.0);
    assert_eq!(m.refraction, 32.0);
    assert_eq!(m.bevel_power, 4.0);
    assert_eq!(m.dispersion, 8.0);
    assert_eq!(m.saturation, 2.5);
    assert_eq!(m.brightness, 0.25);
    assert_eq!(m.contrast, 2.5);
    assert!(approx(m.tint[0], 0.1) && approx(m.tint[1], 0.2) && approx(m.tint[2], 0.3) && approx(m.tint[3], 0.4));
    assert_eq!(m.top_sheen, 0.5);
    assert!(approx(m.bottom_caustic, 0.4), "bottom_caustic={}", m.bottom_caustic);
    assert_eq!(m.rim_width, 32.0);
    assert_eq!(m.light_angle_deg, 270.0);
    assert!(approx(m.noise, 0.15), "noise={}", m.noise);

    // Ordinary repaint commits without backdrop requests must keep existing regions intact.
    child.commit();
    parent.commit();
    client.sync(&mut server);
    assert_eq!(current().len(), 2);

    // New add_region cycle without explicit clear() atomically replaces committed regions.
    let reg2 = mgr.create_region(&client.queue.handle(), ());
    reg2.set_rect(10.0, 10.0, 50.0, 20.0);
    backdrop.add_region(&reg2);
    reg2.destroy();
    child.commit();
    parent.commit();
    client.sync(&mut server);
    assert_eq!(current().len(), 1);
    assert_eq!(current()[0].rect, Rectangle::new((10.0, 10.0).into(), (50.0, 20.0).into()));

    // clear() removes all regions on commit.
    backdrop.clear();
    child.commit();
    parent.commit();
    client.sync(&mut server);
    assert!(current().is_empty());

    // Re-add one region, then destroy() clears on commit and permits re-binding get_backdrop.
    let reg3 = mgr.create_region(&client.queue.handle(), ());
    reg3.set_rect(0.0, 0.0, 40.0, 20.0);
    backdrop.add_region(&reg3);
    reg3.destroy();
    child.commit();
    parent.commit();
    client.sync(&mut server);
    assert_eq!(current().len(), 1);

    backdrop.destroy();
    client.sync(&mut server);
    assert_eq!(current().len(), 1, "destroy should take effect on commit");
    child.commit();
    parent.commit();
    client.sync(&mut server);
    assert!(current().is_empty(), "destroy did not clear regions at commit");

    let rebound = mgr.get_backdrop(&child, &client.queue.handle(), ());
    client.sync(&mut server);
    assert!(client.connection.protocol_error().is_none());
    rebound.destroy();
    mgr.destroy();
    client.sync(&mut server);
}

#[test]
fn afar_backdrop_protocol_errors_reject_invalid_inputs_without_affecting_peers() {
    let mut server = WaylandServer::new().unwrap();
    server.initialize_background_effects();

    let mut healthy = TestClient::connect(&mut server);
    let healthy_globals = bind_afar(&mut healthy, &mut server);
    let healthy_mgr = afar_manager(&healthy_globals);
    let healthy_surface = healthy.create_surface();
    let healthy_backdrop = healthy_mgr.get_backdrop(&healthy_surface, &healthy.queue.handle(), ());
    let healthy_reg = healthy_mgr.create_region(&healthy.queue.handle(), ());
    healthy_reg.set_rect(0.0, 0.0, 40.0, 20.0);
    healthy_backdrop.add_region(&healthy_reg);
    healthy_surface.commit();
    healthy.sync(&mut server);

    // 1. Duplicate get_backdrop -> backdrop_exists (0)
    {
        let mut bad = TestClient::connect(&mut server);
        let globals = bind_afar(&mut bad, &mut server);
        let mgr = afar_manager(&globals);
        let surface = bad.create_surface();
        let _a = mgr.get_backdrop(&surface, &bad.queue.handle(), ());
        let _b = mgr.get_backdrop(&surface, &bad.queue.handle(), ());
        let err = expect_protocol_error(&mut bad, &mut server);
        assert_eq!(err.object_interface, "afar_backdrop_manager_v1");
        assert_eq!(err.code, afar_mgr::Error::BackdropExists as u32);
    }

    // 2. add_region without set_rect -> invalid_region (1)
    {
        let mut bad = TestClient::connect(&mut server);
        let globals = bind_afar(&mut bad, &mut server);
        let mgr = afar_manager(&globals);
        let surface = bad.create_surface();
        let backdrop = mgr.get_backdrop(&surface, &bad.queue.handle(), ());
        let reg = mgr.create_region(&bad.queue.handle(), ());
        backdrop.add_region(&reg);
        let err = expect_protocol_error(&mut bad, &mut server);
        assert_eq!(err.object_interface, "afar_backdrop_surface_v1");
        assert_eq!(err.code, afar_surf::Error::InvalidRegion as u32);
    }

    // 3. More than 32 regions -> too_many_regions (0)
    {
        let mut bad = TestClient::connect(&mut server);
        let globals = bind_afar(&mut bad, &mut server);
        let mgr = afar_manager(&globals);
        let surface = bad.create_surface();
        let backdrop = mgr.get_backdrop(&surface, &bad.queue.handle(), ());
        let reg = mgr.create_region(&bad.queue.handle(), ());
        reg.set_rect(0.0, 0.0, 10.0, 10.0);
        for _ in 0..33 {
            backdrop.add_region(&reg);
        }
        let err = expect_protocol_error(&mut bad, &mut server);
        assert_eq!(err.object_interface, "afar_backdrop_surface_v1");
        assert_eq!(err.code, afar_surf::Error::TooManyRegions as u32);
    }

    // 4. Out-of-range region values -> invalid_value (0)
    for case in 0..4 {
        let mut bad = TestClient::connect(&mut server);
        let globals = bind_afar(&mut bad, &mut server);
        let mgr = afar_manager(&globals);
        let reg = mgr.create_region(&bad.queue.handle(), ());
        match case {
            0 => reg.set_rect(0.0, 0.0, 0.0, 10.0),
            1 => reg.set_blur(12.0, 1.5, 0.0),
            2 => reg.set_corner_exponent(1.5),
            _ => reg.set_noise(0.5),
        }
        let err = expect_protocol_error(&mut bad, &mut server);
        assert_eq!(err.object_interface, "afar_backdrop_region_v1");
        assert_eq!(err.code, afar_reg::Error::InvalidValue as u32);
    }

    // Healthy peer remains completely unaffected.
    healthy.sync(&mut server);
    assert!(healthy.connection.protocol_error().is_none());
    let native_healthy = healthy.server_surface(&server, &healthy_surface);
    with_states(&native_healthy, |states| {
        assert_eq!(
            states
                .cached_state
                .get::<AfarBackdropSurfaceCachedState>()
                .current()
                .regions
                .len(),
            1
        );
    });
}

#[test]
#[ignore = "requires AFAR_BLUR_RENDER_NODE; renders offscreen Liquid Glass optics on GLES"]
fn afar_backdrop_liquid_glass_refracts_disperses_blends_frost_and_precedes_ext_blur() {
    let mut canvas = Canvas::new((240, 160), 1., Transform::Normal);
    let mut server = WaylandServer::new().unwrap();
    server.initialize_background_effects();
    let mut client = TestClient::connect(&mut server);
    let afar_globals = bind_afar(&mut client, &mut server);
    let ext_globals = bind(&mut client, &mut server);
    assert_eq!(
        afar_globals.lock().unwrap().capabilities,
        [afar_mgr::Capability::empty()]
    );
    assert!(
        server
            .enable_background_blur(canvas.device.renderer())
            .unwrap()
    );
    client.sync(&mut server);
    let expected_all = afar_mgr::Capability::Blur
        | afar_mgr::Capability::Refraction
        | afar_mgr::Capability::Dispersion
        | afar_mgr::Capability::ColorAdjust
        | afar_mgr::Capability::Specular
        | afar_mgr::Capability::PerCornerRadius
        | afar_mgr::Capability::Noise;
    assert_eq!(
        afar_globals.lock().unwrap().capabilities,
        [afar_mgr::Capability::empty(), expected_all]
    );

    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: Transform::Normal,
            size: (240, 160).into(),
            scale: 1.,
            location: (0, 0).into(),
            refresh_millihertz: 0,
        },
    );

    // Background pattern:
    // x < 56: pure red
    // 56..72: pure bright green (immediately outside glass left edge at x=72!)
    // 72..140: 2px vertical white/black stripes (tests dispersion & blur)
    // x >= 140: uniform neutral gray 0x404040 (tests top sheen & flat center)
    let background = Native::new(&client);
    let bg_buf = client.buffer(240, 160, wl_shm::Format::Xrgb8888);
    let bg_pixels: Vec<u32> = (0..160)
        .flat_map(|_| {
            (0..240).map(|x| {
                if x < 56 {
                    0xffff0000
                } else if x < 72 {
                    0xff00ff00
                } else if x < 140 {
                    if x % 4 < 2 { 0xffffffff } else { 0xff000000 }
                } else {
                    0xff404040
                }
            })
        })
        .collect();
    write_pixels(&bg_buf.file, 0, &bg_pixels);
    background.map(&mut client, &mut server, &bg_buf);
    server.place_window(&background.id(&server, &client), (0, 0).into());

    // Fully transparent glass card at (72, 24), size (120, 100).
    let glass = Native::new(&client);
    let glass_buf = client.buffer(120, 100, wl_shm::Format::Argb8888);
    write_pixels(&glass_buf.file, 0, &vec![0x00000000; 120 * 100]);
    glass.map(&mut client, &mut server, &glass_buf);
    server.place_window(&glass.id(&server, &client), (72, 24).into());

    let (sharp, _) = canvas.draw(&server);
    let at = |pixels: &[u32], x: usize, y: usize| pixels[y * 240 + x];
    let rgb = |px: u32| (((px >> 16) & 255) as i32, ((px >> 8) & 255) as i32, (px & 255) as i32);

    // Attach ext-background-effect-v1 fallback AND afar_backdrop_v1 Liquid Glass simultaneously.
    let ext_hint = effect(&client, &ext_globals, &glass.surface);
    let ext_reg = client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_region(&client.queue.handle(), ());
    ext_reg.add(0, 0, 120, 100);
    ext_hint.set_blur_region(Some(&ext_reg));
    ext_reg.destroy();

    let mgr = afar_manager(&afar_globals);
    let backdrop = mgr.get_backdrop(&glass.surface, &client.queue.handle(), ());
    let reg = mgr.create_region(&client.queue.handle(), ());
    reg.set_rect(0.0, 0.0, 120.0, 100.0);
    reg.set_corner_radius(20.0, 20.0, 4.0, 4.0);
    reg.set_corner_exponent(2.8);
    reg.set_blur(18.0, 0.9, 0.0);
    reg.set_refraction(18.0, 12.0, afar_reg::BevelProfile::Spherical, 1.0);
    reg.set_dispersion(3.0);
    reg.set_color_adjust(1.3, 0.0, 1.0);
    reg.set_specular(0.5, 0.4, 4.0, -90.0);
    backdrop.add_region(&reg);
    glass.surface.commit();
    client.sync(&mut server);

    let (rendered, changed) = canvas.draw(&server);
    assert!(changed);
    assert!(!canvas.draw(&server).1, "idle Liquid Glass scheduled another frame");

    // 1. Outward bevel refraction pulls bright green from outside x=56..72 into left bevel edge (x=73..76).
    let (r_edge, g_edge, b_edge) = rgb(at(&rendered, 74, 74));
    assert!(
        g_edge > 140 && g_edge > r_edge + 60 && g_edge > b_edge + 60,
        "left bevel did not refract outside green into glass rim: rgb=({r_edge}, {g_edge}, {b_edge})"
    );

    // 2. Symmetric RGB chromatic dispersion splits R and B across high-contrast transitions in the bevel,
    //    while the flat neutral center has zero chromatic split.
    let max_bevel_rb_diff = (73..86)
        .map(|x| {
            let (r, _, b) = rgb(at(&rendered, x, 74));
            (r - b).abs()
        })
        .max()
        .unwrap();
    assert!(
        max_bevel_rb_diff >= 25,
        "expected strong chromatic R/B separation in refractive bevel, max |R-B|={max_bevel_rb_diff}"
    );
    let (rc, gc, bc) = rgb(at(&rendered, 165, 74));
    assert!(
        (rc - bc).abs() <= 2 && (rc - gc).abs() <= 2,
        "flat neutral center should not exhibit chromatic aberration: rgb=({rc}, {gc}, {bc})"
    );

    // 3. Asymmetric corners: top-left (r=20) leaves (74, 26) uncovered, bottom-right (r=4) covers (189, 121).
    assert_eq!(
        at(&rendered, 74, 26),
        at(&sharp, 74, 26),
        "top-left rounded corner (r=20) leaked backdrop outside mask"
    );
    assert_ne!(
        at(&rendered, 189, 121),
        at(&sharp, 189, 121),
        "bottom-right tight corner (r=4) should be covered by glass"
    );

    // 4. Directional top sheen brightens top rim over uniform 0x404040 gray compared to interior.
    let (r_top, _, _) = rgb(at(&rendered, 165, 25));
    assert!(
        r_top > rc + 25,
        "top rim sheen did not brighten top edge: top={r_top}, center={rc}"
    );

    // 5. Suspending GPU capabilities withdraws all capability bits and restores exact sharp pixels.
    server.suspend_background_blur();
    client.sync(&mut server);
    assert_eq!(
        afar_globals.lock().unwrap().capabilities.last(),
        Some(&afar_mgr::Capability::empty())
    );
    assert_eq!(canvas.draw(&server).0, sharp);
    assert!(
        server
            .enable_background_blur(canvas.device.renderer())
            .unwrap()
    );
    client.sync(&mut server);
    assert_eq!(canvas.draw(&server).0, rendered);

    // 6. Pure crystal zero-blur lens with tint skips blur passes cleanly.
    let crystal = mgr.create_region(&client.queue.handle(), ());
    crystal.set_rect(0.0, 0.0, 120.0, 100.0);
    crystal.set_blur(0.0, 0.0, 0.0);
    crystal.set_tint(0.0, 0.5, 1.0, 0.5);
    backdrop.add_region(&crystal);
    crystal.destroy();
    glass.surface.commit();
    client.sync(&mut server);
    let (tinted, _) = canvas.draw(&server);
    let (rt, gt, bt) = rgb(at(&tinted, 165, 74));
    assert!(
        bt > gt && gt > rt && (bt - 159).abs() <= 4 && (rt - 32).abs() <= 4,
        "zero-blur tinted lens produced unexpected color over 0x404040: rgb=({rt}, {gt}, {bt})"
    );

    // 7. Clearing afar_backdrop_v1 falls back seamlessly to committed ext-background-effect-v1 blur.
    backdrop.clear();
    glass.surface.commit();
    client.sync(&mut server);
    let (fallback, _) = canvas.draw(&server);
    let (rf, gf, bf) = rgb(at(&fallback, 100, 74));
    assert!(
        (60..195).contains(&rf) && (rf - gf).abs() <= 2 && (rf - bf).abs() <= 2,
        "clearing afar_backdrop_v1 did not fall back cleanly to ext-background-effect-v1 blur: rgb=({rf}, {gf}, {bf})"
    );

    reg.destroy();
    backdrop.destroy();
    ext_hint.destroy();
    mgr.destroy();
    client.sync(&mut server);
}

#[test]
#[ignore = "requires AFAR_BLUR_RENDER_NODE; verifies Liquid Glass corner and light orientation on rotated output"]
fn afar_backdrop_liquid_glass_respects_rotated_output_transforms() {
    for transform in [
        Transform::Normal,
        Transform::_90,
        Transform::Flipped180,
        Transform::Flipped90,
    ] {
        let output_phys: Size<i32, Physical> = (180, 120).into();
        let mut canvas = Canvas::new((180, 120), 1.5, transform);
        let mut server = WaylandServer::new().unwrap();
        assert!(
            server
                .enable_background_blur(canvas.device.renderer())
                .unwrap()
        );
        server.publish_output(
            OutputDescription::nested(),
            OutputConfiguration {
                transform: Transform::Normal,
                size: output_phys,
                scale: 1.5,
                location: (0, 0).into(),
                refresh_millihertz: 0,
            },
        );
        let mut client = TestClient::connect(&mut server);
        let globals = bind_afar(&mut client, &mut server);

        // Logical size is 120x80 at scale 1.5.
        let bg = Native::new(&client);
        let bg_buf = scene::solid(&client, (120, 80), 0xff404040);
        bg.map(&mut client, &mut server, &bg_buf);
        server.place_window(&bg.id(&server, &client), (0, 0).into());

        let glass = Native::new(&client);
        let glass_buf = client.buffer(80, 60, wl_shm::Format::Argb8888);
        write_pixels(&glass_buf.file, 0, &vec![0x00000000; 80 * 60]);
        glass.map(&mut client, &mut server, &glass_buf);
        server.place_window(&glass.id(&server, &client), (20, 10).into());

        let sharp = canvas.draw(&server).0;

        let mgr = afar_manager(&globals);
        let backdrop = mgr.get_backdrop(&glass.surface, &client.queue.handle(), ());
        let reg = mgr.create_region(&client.queue.handle(), ());
        reg.set_rect(0.0, 0.0, 80.0, 60.0);
        // Only top-left corner rounded (r=18), other 3 corners sharp (0).
        reg.set_corner_radius(18.0, 0.0, 0.0, 0.0);
        reg.set_blur(10.0, 0.8, 0.0);
        reg.set_tint(0.0, 0.3, 0.8, 0.4);
        reg.set_specular(0.6, 0.0, 4.0, -90.0);
        backdrop.add_region(&reg);
        glass.surface.commit();
        client.sync(&mut server);

        let rendered = canvas.draw(&server).0;
        let raw_size = transform.transform_size(output_phys);
        let frame_transform = transform.invert();
        let sample_output = |pixels: &[u32], ox: i32, oy: i32| {
            let r = frame_transform.transform_rect_in(
                Rectangle::new((ox, oy).into(), (1, 1).into()),
                &output_phys,
            );
            let rx = r.loc.x.clamp(0, raw_size.w - 1) as usize;
            let ry = r.loc.y.clamp(0, raw_size.h - 1) as usize;
            pixels[ry * raw_size.w as usize + rx]
        };

        // Glass physical rect in output coords is x=30..150, y=15..105.
        // Top-left corner (32, 17) is outside r=18*1.5=27 rounding -> equals sharp gray.
        assert_eq!(
            sample_output(&rendered, 32, 17),
            sample_output(&sharp, 32, 17),
            "top-left rounded corner misplaced under {transform:?}"
        );
        // Bottom-right sharp corner (147, 102) must be tinted by the glass.
        assert_ne!(
            sample_output(&rendered, 147, 102),
            sample_output(&sharp, 147, 102),
            "bottom-right sharp corner misplaced under {transform:?}"
        );
        // Top edge center (90, 17) must be brighter than bottom edge center (90, 102) due to -90deg top sheen.
        let top_r = ((sample_output(&rendered, 90, 17) >> 16) & 255) as i32;
        let bot_r = ((sample_output(&rendered, 90, 102) >> 16) & 255) as i32;
        assert!(
            top_r > bot_r + 20,
            "top sheen direction broke under {transform:?}: top_r={top_r}, bot_r={bot_r}"
        );
    }
}

#[test]
#[ignore = "requires AFAR_BLUR_RENDER_NODE; verifies multi-pill Top Bar independent rounded SDF blur"]
fn ext_background_effect_multi_pill_top_bar_clips_each_pill_independently() {
    let mut canvas = Canvas::new((300, 48), 1., Transform::Normal);
    let mut server = WaylandServer::new().unwrap();
    assert!(
        server
            .enable_background_blur(canvas.device.renderer())
            .unwrap()
    );
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: Transform::Normal,
            size: (300, 48).into(),
            scale: 1.,
            location: (0, 0).into(),
            refresh_millihertz: 0,
        },
    );

    let mut client = TestClient::connect(&mut server);
    let below = Native::new(&client);
    let bg_buf = client.buffer(300, 48, wl_shm::Format::Xrgb8888);
    let bg_pixels: Vec<u32> = (0..48)
        .flat_map(|_| (0..300).map(|x| if x % 4 < 2 { 0xffffffff } else { 0xff000000 }))
        .collect();
    write_pixels(&bg_buf.file, 0, &bg_pixels);
    below.map(&mut client, &mut server, &bg_buf);
    server.place_window(&below.id(&server, &client), (0, 0).into());

    let mut shell = super::layer::Shell::new(&mut server);
    let bar = shell.layer(
        Layer::Top,
        (300, 40),
        Anchor::Top | Anchor::Left | Anchor::Right,
        0,
        KeyboardInteractivity::None,
    );
    let _initial = bar.map(&mut shell, &mut server, (300, 40), 0x00000000);
    let glass = shell.client.buffer(300, 40, wl_shm::Format::Argb8888);
    write_pixels(&glass.file, 0, &vec![0x00000000; 300 * 40]);
    glass.attach(&bar.surface);
    bar.surface.commit();
    shell.client.sync(&mut server);

    let sharp = canvas.draw(&server).0;
    let at = |pixels: &[u32], x: usize, y: usize| pixels[y * 300 + x];

    let globals = bind(&mut shell.client, &mut server);
    let hint = effect(&shell.client, &globals, &bar.surface);
    let pills = [
        ((8, 4), (80, 32), 12.0),
        ((110, 4), (80, 32), 12.0),
        ((212, 4), (80, 32), 12.0),
    ];
    let wl_region = rounded_wl_region(&shell.client, &pills);
    hint.set_blur_region(Some(&wl_region));
    wl_region.destroy();
    bar.surface.commit();
    shell.client.sync(&mut server);

    let blurred = canvas.draw(&server).0;

    // Each pill interior must be blurred into mid-gray.
    for cx in [48usize, 150, 252] {
        let px = at(&blurred, cx, 20) & 255;
        assert!(
            (70..185).contains(&px),
            "pill center x={cx} was not blurred: {px}"
        );
    }

    // Gaps between pills must remain completely unblurred.
    for gx in [98usize, 200] {
        assert_eq!(
            at(&blurred, gx, 20),
            at(&sharp, gx, 20),
            "gap x={gx} between top-bar pills was unexpectedly blurred"
        );
    }

    // Rounded corner cutouts (top-left of EACH of the 3 pills) must remain unblurred.
    for corner_x in [9usize, 111, 213] {
        assert_eq!(
            at(&blurred, corner_x, 5),
            at(&sharp, corner_x, 5),
            "rounded corner cutout at x={corner_x}, y=5 escaped pill SDF mask"
        );
    }
}
