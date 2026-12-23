use super::*;
use crate::{
    backend::DeviceRenderer,
    composition::{OutputCompositor, OutputGeometry},
};
use smithay::{
    backend::renderer::{Texture, element::RenderElementStates, gles::GlesTexture},
    utils::{DeviceFd, Logical, Point},
    wayland::{background_effect::BackgroundEffectSurfaceCachedState, compositor::with_states},
};
use wayland_protocols::ext::background_effect::v1::client::{
    ext_background_effect_manager_v1 as manager, ext_background_effect_surface_v1 as effect,
};

#[derive(Default)]
struct Globals {
    manager: Option<manager::ExtBackgroundEffectManagerV1>,
    capabilities: Vec<manager::Capability>,
}
type Registry = Arc<Mutex<Globals>>;

mod liquid_glass;
mod multi_output;
mod subsurface;

impl Dispatch<wl_registry::WlRegistry, Registry> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        globals: &Registry,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "ext_background_effect_manager_v1"
        {
            assert_eq!(version, 1);
            globals.lock().unwrap().manager = Some(registry.bind(name, 1, qh, globals.clone()));
        }
    }
}
impl Dispatch<manager::ExtBackgroundEffectManagerV1, Registry> for Probe {
    fn event(
        _: &mut Self,
        _: &manager::ExtBackgroundEffectManagerV1,
        event: manager::Event,
        globals: &Registry,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let manager::Event::Capabilities { flags } = event {
            globals
                .lock()
                .unwrap()
                .capabilities
                .push(flags.into_result().unwrap());
        }
    }
}
delegate_noop!(Probe: effect::ExtBackgroundEffectSurfaceV1);

fn bind(client: &mut TestClient, server: &mut WaylandServer) -> Registry {
    let globals = Registry::default();
    client
        .connection
        .display()
        .get_registry(&client.queue.handle(), globals.clone());
    client.sync(server);
    client.sync(server);
    globals
}

fn effect(
    client: &TestClient,
    globals: &Registry,
    surface: &wl_surface::WlSurface,
) -> effect::ExtBackgroundEffectSurfaceV1 {
    globals
        .lock()
        .unwrap()
        .manager
        .as_ref()
        .unwrap()
        .get_background_effect(surface, &client.queue.handle(), ())
}

#[test]
fn blur_regions_commit_atomically_and_copy_client_regions() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    assert!(
        bind(&mut client, &mut server)
            .lock()
            .unwrap()
            .manager
            .is_none(),
        "a server without a verified renderer advertised blur"
    );
    server.initialize_background_effects();
    let globals = bind(&mut client, &mut server);
    assert_eq!(
        globals.lock().unwrap().capabilities,
        [manager::Capability::empty()]
    );
    let parent = client.create_surface();
    let child = client.create_surface();
    let _sub = client.subsurface(&child, &parent);
    let image = scene::solid(&client, (32, 24), 0xffff0000);
    image.attach(&parent);
    image.attach(&child);
    child.commit();
    parent.commit();
    client.sync(&mut server);
    let hint = effect(&client, &globals, &child);
    let region = client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_region(&client.queue.handle(), ());
    region.add(1, 2, 20, 12);
    region.subtract(4, 5, 2, 3);
    hint.set_blur_region(Some(&region));
    region.add(100, 100, 1, 1);
    region.destroy();
    let native_child = client.server_surface(&server, &child);
    let current = || {
        with_states(&native_child, |states| {
            states
                .cached_state
                .get::<BackgroundEffectSurfaceCachedState>()
                .current()
                .blur_region
                .clone()
        })
    };
    client.sync(&mut server);
    assert!(current().is_none());
    child.commit();
    client.sync(&mut server);
    assert!(
        current().is_none(),
        "synchronized child's blur escaped its parent's commit"
    );
    parent.commit();
    client.sync(&mut server);
    let state = current().unwrap();
    assert!(state.contains((2, 3)));
    assert!(!state.contains((4, 5)));
    assert!(
        !state.contains((100, 100)),
        "set_blur_region retained the client's mutable wl_region"
    );
    hint.destroy();
    client.sync(&mut server);
    assert!(current().is_some());
    child.commit();
    parent.commit();
    client.sync(&mut server);
    assert!(
        current().is_none(),
        "destroy did not remove the blur at commit"
    );
}

pub(super) struct Canvas {
    device: DeviceRenderer,
    texture: GlesTexture,
    output: OutputCompositor,
    age: usize,
    scale: f64,
}
impl Canvas {
    pub(super) fn new(size: (i32, i32), scale: f64, transform: Transform) -> Self {
        let node = std::env::var_os("AFAR_BLUR_RENDER_NODE")
            .expect("set AFAR_BLUR_RENDER_NODE to an isolated render node");
        let file = File::options().read(true).write(true).open(node).unwrap();
        let mut device =
            DeviceRenderer::new(DeviceFd::from(std::os::fd::OwnedFd::from(file))).unwrap();
        let texture = device
            .renderer()
            .create_buffer(
                Fourcc::Argb8888,
                transform
                    .transform_size(Size::<i32, Physical>::from(size))
                    .to_logical(1)
                    .to_buffer(1, Transform::Normal),
            )
            .unwrap();
        Self {
            device,
            texture,
            output: OutputCompositor::new(OutputGeometry {
                size: transform.transform_size(Size::<i32, Physical>::from(size)),
                scale: scale.into(),
                transform,
            }),
            age: 0,
            scale,
        }
    }
    fn submit(&mut self, server: &WaylandServer) -> bool {
        self.submit_on(server, None, (0, 0).into()).0
    }
    fn submit_on(
        &mut self,
        server: &WaylandServer,
        output: Option<&smithay::output::WeakOutput>,
        origin: Point<i32, Logical>,
    ) -> (bool, RenderElementStates) {
        let renderer = self.device.renderer();
        let elements = server
            .scene_render_elements(renderer, output, origin, self.scale.into())
            .unwrap();
        let mut target = renderer.bind(&mut self.texture).unwrap();
        let result = self
            .output
            .render(
                renderer,
                &mut target,
                self.age,
                &elements,
                Color32F::new(0., 0., 0., 1.),
            )
            .unwrap();
        result.sync.wait().unwrap();
        self.age = 1;
        (result.damage.is_some(), result.states)
    }
    pub(super) fn draw(&mut self, server: &WaylandServer) -> (Vec<u32>, bool) {
        self.draw_on(server, None, (0, 0).into())
    }
    fn draw_on(
        &mut self,
        server: &WaylandServer,
        output: Option<&smithay::output::WeakOutput>,
        origin: Point<i32, Logical>,
    ) -> (Vec<u32>, bool) {
        let (pixels, changed, _) = self.render_on(server, output, origin);
        (pixels, changed)
    }
    pub(super) fn render_on(
        &mut self,
        server: &WaylandServer,
        output: Option<&smithay::output::WeakOutput>,
        origin: Point<i32, Logical>,
    ) -> (Vec<u32>, bool, RenderElementStates) {
        let (changed, states) = self.submit_on(server, output, origin);
        let renderer = self.device.renderer();
        let size = self.texture.size();
        let target = renderer.bind(&mut self.texture).unwrap();
        let mapping = renderer
            .copy_framebuffer(&target, Rectangle::from_size(size), Fourcc::Argb8888)
            .unwrap();
        let pixels = renderer
            .map_texture(&mapping)
            .unwrap()
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(u32::from_ne_bytes)
            .collect();
        (pixels, changed, states)
    }
}

#[test]
#[ignore = "requires AFAR_BLUR_RENDER_NODE; renders offscreen without DRM master or a host window"]
fn desktop_blur_filters_only_background_tracks_damage_and_stops_at_idle() {
    let mut canvas = Canvas::new((96, 64), 1., Transform::Normal);
    let mut server = WaylandServer::new().unwrap();
    assert!(
        server
            .enable_background_blur(canvas.device.renderer())
            .unwrap()
    );
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (96, 64).into(),
            scale: 1.,
            location: (0, 0).into(),
            refresh_millihertz: 0,
        },
    );
    let mut client = TestClient::connect(&mut server);
    let globals = bind(&mut client, &mut server);
    let background = Native::new(&client);
    let foreground = Native::new(&client);
    let image = client.buffer(96, 64, wl_shm::Format::Xrgb8888);
    let pixels: Vec<_> = (0..64)
        .flat_map(|y| {
            (0..96).map(move |x| {
                if x % 4 < 2 {
                    if y < 32 { 0xffff0000 } else { 0xff00ff00 }
                } else {
                    0xff000000
                }
            })
        })
        .collect();
    write_pixels(&image.file, 0, &pixels);
    background.map(&mut client, &mut server, &image);
    server.place_window(&background.id(&server, &client), (0, 0).into());
    let glass = client.buffer(64, 40, wl_shm::Format::Argb8888);
    let mut glass_pixels = vec![0x40000000; 64 * 40];
    glass_pixels[10 * 64 + 32] = 0xffffffff;
    write_pixels(&glass.file, 0, &glass_pixels);
    foreground.map(&mut client, &mut server, &glass);
    let id = foreground.id(&server, &client);
    server.place_window(&id, (16, 8).into());
    let (sharp, _) = canvas.draw(&server);
    assert!(!canvas.draw(&server).1);
    let hint = effect(&client, &globals, &foreground.surface);
    let region = client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_region(&client.queue.handle(), ());
    region.add(0, 0, 64, 40);
    region.subtract(0, 0, 12, 40);
    hint.set_blur_region(Some(&region));
    region.destroy();
    client.sync(&mut server);
    assert_eq!(
        canvas.draw(&server),
        (sharp.clone(), false),
        "pending blur changed pixels"
    );
    foreground.surface.commit();
    client.sync(&mut server);
    let (blurred, changed) = canvas.draw(&server);
    assert!(changed);
    let at = |pixels: &[u32], x: usize, y: usize| pixels[y * 96 + x];
    assert_eq!(
        at(&blurred, 48, 18),
        0xffffffff,
        "foreground content was included in its own blur"
    );
    assert_eq!(
        at(&blurred, 20, 16),
        at(&sharp, 20, 16),
        "subtracted blur region was painted"
    );
    for x in 40..48 {
        let red = (at(&blurred, x, 16) >> 16) & 255;
        assert!(
            (40..150).contains(&red),
            "desktop pixels were not blurred: x={x}, pixel={:#x}",
            at(&blurred, x, 16)
        );
    }
    assert_eq!(
        at(&blurred, 90, 16),
        at(&sharp, 90, 16),
        "filter sampling margin was composited outside the surface"
    );
    assert!(!canvas.draw(&server).1, "idle blur scheduled another frame");
    server.suspend_background_blur();
    client.sync(&mut server);
    assert_eq!(
        globals.lock().unwrap().capabilities,
        [manager::Capability::Blur, manager::Capability::empty()]
    );
    assert_eq!(
        canvas.draw(&server).0,
        sharp,
        "withdrawing renderer support left a cached blur visible"
    );
    let rebound = bind(&mut client, &mut server);
    assert_eq!(
        rebound.lock().unwrap().capabilities,
        [manager::Capability::empty()]
    );
    assert!(
        server
            .enable_background_blur(canvas.device.renderer())
            .unwrap()
    );
    client.sync(&mut server);
    assert_eq!(
        globals.lock().unwrap().capabilities.last(),
        Some(&manager::Capability::Blur)
    );
    assert_eq!(
        rebound.lock().unwrap().capabilities,
        [manager::Capability::empty(), manager::Capability::Blur]
    );
    assert_eq!(
        canvas.draw(&server).0,
        blurred,
        "capability restoration lost the committed region"
    );
    rebound.lock().unwrap().manager.take().unwrap().destroy();
    client.sync(&mut server);
    server.suspend_background_blur();
    assert!(
        server
            .enable_background_blur(canvas.device.renderer())
            .unwrap()
    );
    client.sync(&mut server);
    assert!(
        !canvas.draw(&server).1,
        "unchanged restored capabilities caused unnecessary damage"
    );
    server.set_appearance(Appearance {
        corner_radius: 8,
        ..Appearance::default()
    });
    assert_eq!(
        canvas.draw(&server).0[8 * 96 + 79],
        pixels[8 * 96 + 79],
        "background blur escaped the compositor's rounded corner"
    );
    server.set_appearance(Appearance::default());
    assert_eq!(canvas.draw(&server).0, blurred);
    let alpha = client.probe.alpha_modifier.as_ref().unwrap().get_surface(
        &foreground.surface,
        &client.queue.handle(),
        (),
    );
    alpha.set_multiplier(0);
    foreground.surface.commit();
    client.sync(&mut server);
    assert_eq!(
        canvas.draw(&server).0,
        pixels,
        "an invisible surface retained a visible blur"
    );
    alpha.destroy();
    foreground.surface.commit();
    client.sync(&mut server);
    assert_eq!(canvas.draw(&server).0, blurred);
    let margin_update = client.buffer(96, 64, wl_shm::Format::Xrgb8888);
    let mut margin_pixels = pixels.clone();
    for y in 8..48 {
        margin_pixels[y * 96 + 24..y * 96 + 28].fill(0xff0000ff);
    }
    write_pixels(&margin_update.file, 0, &margin_pixels);
    background.surface.attach(Some(&margin_update.proxy), 0, 0);
    background.surface.damage_buffer(24, 8, 4, 40);
    background.surface.commit();
    client.sync(&mut server);
    let (margin_changed, _) = canvas.draw(&server);
    assert!(
        at(&margin_changed, 28, 16) & 255 > at(&blurred, 28, 16) & 255,
        "damage outside the blur region did not update its sampling margin"
    );
    let updated_image = scene::solid(&client, (96, 64), 0xff0000ff);
    updated_image.attach(&background.surface);
    background.surface.damage_buffer(0, 0, 96, 64);
    background.surface.commit();
    client.sync(&mut server);
    let (updated, changed) = canvas.draw(&server);
    assert!(changed);
    assert_eq!(
        at(&updated, 44, 16) & 0xffffff,
        0x0000bf,
        "background-only damage did not recapture the effect"
    );
    assert!(!canvas.draw(&server).1);
    hint.set_blur_region(None);
    client.sync(&mut server);
    assert!(!canvas.draw(&server).1);
    foreground.surface.commit();
    client.sync(&mut server);
    assert!(canvas.draw(&server).1);
    assert!(!canvas.draw(&server).1);
    drop((background, foreground, hint));
    client.disconnect(&mut server);
    canvas.draw(&server);
    assert!(!canvas.draw(&server).1);
}

#[test]
#[ignore = "requires AFAR_BLUR_RENDER_NODE; renders offscreen"]
fn blur_preserves_background_orientation_at_fractional_scale_and_output_transforms() {
    for transform in [
        Transform::Normal,
        Transform::Flipped180,
        Transform::_90,
        Transform::Flipped90,
    ] {
        let mut canvas = Canvas::new((96, 72), 1.5, transform);
        let mut server = WaylandServer::new().unwrap();
        assert!(
            server
                .enable_background_blur(canvas.device.renderer())
                .unwrap()
        );
        server.publish_output(
            OutputDescription::nested(),
            OutputConfiguration {
                transform: smithay::utils::Transform::Normal,
                size: (96, 72).into(),
                scale: 1.5,
                location: (0, 0).into(),
                refresh_millihertz: 0,
            },
        );
        let mut client = TestClient::connect(&mut server);
        let globals = bind(&mut client, &mut server);
        let below = Native::new(&client);
        let above = Native::new(&client);
        let pixels: Vec<_> = (0..48)
            .flat_map(|y| {
                (0..64).map(move |x| match (x < 32, y < 24) {
                    (true, true) => 0xffff0000,
                    (false, true) => 0xff00ff00,
                    (true, false) => 0xff0000ff,
                    (false, false) => 0xffffffff,
                })
            })
            .collect();
        let image = client.buffer(64, 48, wl_shm::Format::Xrgb8888);
        write_pixels(&image.file, 0, &pixels);
        below.map(&mut client, &mut server, &image);
        server.place_window(&below.id(&server, &client), (0, 0).into());
        let glass = client.buffer(64, 48, wl_shm::Format::Argb8888);
        write_pixels(&glass.file, 0, &vec![0x20000000; 64 * 48]);
        above.map(&mut client, &mut server, &glass);
        server.place_window(&above.id(&server, &client), (0, 0).into());
        let sharp = canvas.draw(&server).0;
        let hint = effect(&client, &globals, &above.surface);
        let region = client
            .probe
            .compositor
            .as_ref()
            .unwrap()
            .create_region(&client.queue.handle(), ());
        region.add(0, 0, 64, 48);
        hint.set_blur_region(Some(&region));
        region.destroy();
        above.surface.commit();
        client.sync(&mut server);
        let blurred = canvas.draw(&server).0;
        let size = transform.transform_size(Size::<i32, Physical>::from((96, 72)));
        for index in [
            0,
            size.w as usize - 1,
            ((size.h - 1) * size.w) as usize,
            (size.h * size.w - 1) as usize,
        ] {
            for shift in [0, 8, 16] {
                assert!(
                    ((blurred[index] >> shift & 255) as i32 - (sharp[index] >> shift & 255) as i32)
                        .abs()
                        <= 2,
                    "blur sampled outside the active scratch texture at an output edge for {transform:?}"
                );
            }
        }
        let mut stable = 0;
        let mut changed = 0;
        for y in 18..size.h - 18 {
            for x in 18..size.w - 18 {
                let index = (y * size.w + x) as usize;
                if blurred[index] != sharp[index] {
                    changed += 1;
                }
                if (-14..=14).all(|dy| {
                    (-14..=14)
                        .all(|dx| sharp[((y + dy) * size.w + x + dx) as usize] == sharp[index])
                }) {
                    stable += 1;
                    for shift in [0, 8, 16] {
                        assert!(
                            ((blurred[index] >> shift & 255) as i32
                                - (sharp[index] >> shift & 255) as i32)
                                .abs()
                                <= 2,
                            "blur changed orientation for {transform:?} at {x},{y}: sharp={:#x}, blurred={:#x}",
                            sharp[index],
                            blurred[index]
                        );
                    }
                }
            }
        }
        assert!(stable > 10, "orientation check had no uniform samples");
        assert!(
            changed > 100,
            "{transform:?} did not blur the color boundaries"
        );
        assert!(!canvas.draw(&server).1);
    }
}

#[test]
#[ignore = "requires AFAR_BLUR_RENDER_NODE; renders offscreen"]
fn layer_blur_is_hidden_by_session_lock_and_retired_on_shell_disconnect() {
    use wayland_protocols_wlr::layer_shell::v1::client::{
        zwlr_layer_shell_v1::Layer,
        zwlr_layer_surface_v1::{Anchor, KeyboardInteractivity},
    };
    let mut canvas = Canvas::new((96, 64), 1., Transform::Normal);
    let mut server = WaylandServer::new().unwrap();
    assert!(
        server
            .enable_background_blur(canvas.device.renderer())
            .unwrap()
    );
    server.enable_session_lock();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (96, 64).into(),
            scale: 1.,
            location: (0, 0).into(),
            refresh_millihertz: 0,
        },
    );
    let mut client = TestClient::connect(&mut server);
    let below = Native::new(&client);
    let background = client.buffer(96, 64, wl_shm::Format::Xrgb8888);
    let pixels: Vec<_> = (0..96 * 64)
        .map(|i| {
            if i % 96 % 4 < 2 {
                0xffffffff
            } else {
                0xff000000
            }
        })
        .collect();
    write_pixels(&background.file, 0, &pixels);
    below.map(&mut client, &mut server, &background);
    server.place_window(&below.id(&server, &client), (0, 0).into());
    let sharp = canvas.draw(&server).0;
    let mut shell = super::layer::Shell::new(&mut server);
    let panel = shell.layer(
        Layer::Overlay,
        (64, 40),
        Anchor::empty(),
        0,
        KeyboardInteractivity::None,
    );
    let _initial = panel.map(&mut shell, &mut server, (64, 40), 0xffffffff);
    let glass = shell.client.buffer(64, 40, wl_shm::Format::Argb8888);
    write_pixels(&glass.file, 0, &vec![0x40000000; 64 * 40]);
    let globals = bind(&mut shell.client, &mut server);
    let hint = effect(&shell.client, &globals, &panel.surface);
    let region = shell
        .client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_region(&shell.client.queue.handle(), ());
    region.add(-100, -100, 10000, 10000);
    hint.set_blur_region(Some(&region));
    region.destroy();
    glass.attach(&panel.surface);
    panel.surface.commit();
    shell.client.sync(&mut server);
    let blurred = canvas.draw(&server).0;
    assert_ne!(blurred, sharp);
    assert!((40..150).contains(&(blurred[24 * 96 + 40] & 255)));
    assert_eq!(
        blurred[0], sharp[0],
        "layer blur escaped its surface bounds"
    );
    assert!(!canvas.draw(&server).1);
    let mut lock = super::session_lock::Locker::new(&mut server);
    assert!(
        canvas
            .draw(&server)
            .0
            .iter()
            .all(|pixel| *pixel == 0xff000000),
        "desktop blur leaked while the lock was establishing"
    );
    lock.map(&mut server);
    lock.confirm(&mut server);
    assert!(
        canvas
            .draw(&server)
            .0
            .iter()
            .all(|pixel| *pixel == 0xff00ff00),
        "desktop blur leaked into the lock surface"
    );
    lock.unlock(&mut server);
    assert_eq!(
        canvas.draw(&server).0,
        blurred,
        "unlock reused a protected-frame background"
    );
    shell.client.disconnect(&mut server);
    assert_eq!(
        canvas.draw(&server).0,
        sharp,
        "shell disconnect retained its blur"
    );
    assert!(!canvas.draw(&server).1);
}

#[test]
#[ignore = "requires AFAR_BLUR_RENDER_NODE; offscreen moving-window and background-update workload"]
fn moving_large_blurred_window_erases_old_positions_and_returns_to_idle() {
    let mut canvas = Canvas::new((1280, 720), 1., Transform::Normal);
    let mut server = WaylandServer::new().unwrap();
    server.initialize_background_effects();
    let mut client = TestClient::connect(&mut server);
    let globals = bind(&mut client, &mut server);
    assert_eq!(
        globals.lock().unwrap().capabilities,
        [manager::Capability::empty()]
    );
    assert!(
        server
            .enable_background_blur(canvas.device.renderer())
            .unwrap()
    );
    client.sync(&mut server);
    assert_eq!(
        globals.lock().unwrap().capabilities,
        [manager::Capability::empty(), manager::Capability::Blur]
    );
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (1280, 720).into(),
            scale: 1.,
            location: (0, 0).into(),
            refresh_millihertz: 0,
        },
    );
    let below = Native::new(&client);
    let above = Native::new(&client);
    let backgrounds = [
        scene::solid(&client, (1280, 720), 0xff3060c0),
        scene::solid(&client, (1280, 720), 0xffc06030),
    ];
    below.map(&mut client, &mut server, &backgrounds[0]);
    server.place_window(&below.id(&server, &client), (0, 0).into());
    let glass = client.buffer(800, 400, wl_shm::Format::Argb8888);
    write_pixels(&glass.file, 0, &vec![0x40000000; 800 * 400]);
    above.map(&mut client, &mut server, &glass);
    let id = above.id(&server, &client);
    server.place_window(&id, (100, 100).into());
    let hint = effect(&client, &globals, &above.surface);
    let region = client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_region(&client.queue.handle(), ());
    region.add(0, 0, 800, 400);
    hint.set_blur_region(Some(&region));
    region.destroy();
    above.surface.commit();
    client.sync(&mut server);
    for enabled in [false, true] {
        if enabled {
            assert!(
                server
                    .enable_background_blur(canvas.device.renderer())
                    .unwrap()
            );
        } else {
            server.suspend_background_blur();
        }
        client.sync(&mut server);
        canvas.submit(&server);
        let start = Instant::now();
        for index in 0..32 {
            backgrounds[index % 2].attach(&below.surface);
            below.surface.commit();
            client.sync(&mut server);
            server.place_window(&id, (100 + (index % 2) as i32 * 200, 100).into());
            assert!(
                canvas.submit(&server),
                "changed background and placement were not rendered"
            );
        }
        println!(
            "1280x720 offscreen workload blur={enabled}: 32 Wayland updates, moves, submissions and GPU completions in {:?}; no pixel readback in timed section",
            start.elapsed()
        );
        assert!(
            !canvas.submit(&server),
            "settled window or blur continued redrawing"
        );
        let pixels = canvas.draw(&server).0;
        assert_eq!(
            pixels[200 * 1280 + 104],
            0xffc06030,
            "moving the window left its old material behind"
        );
    }
}
