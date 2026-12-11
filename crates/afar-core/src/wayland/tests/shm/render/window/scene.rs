use std::time::{Duration, Instant};

use crate::composition::{OutputCompositor, OutputGeometry};
use smithay::backend::input::InputTime;
use smithay::utils::{Logical, Point, Scale};
use wayland_client::protocol::wl_region;

use super::*;

mod multi_output;

delegate_noop!(Probe: wl_region::WlRegion);

const RED: u32 = 0xffff0000;
const GREEN: u32 = 0xff00ff00;
const BLUE: u32 = 0xff0000ff;
const WHITE: u32 = 0xffffffff;
const BLACK: u32 = 0xff000000;

#[test]
fn snap_picker_highlights_the_selected_tile_and_only_its_destination() {
    let mut canvas = Canvas::new((200, 120), (0, 0), 1.);
    assert_snap_picker_pixels(|server, output| {
        let (pixels, changed, _) = canvas.render_on(server, Some(output));
        (pixels, changed)
    });
}

#[test]
#[ignore = "requires AFAR_BLUR_RENDER_NODE; verifies snap picker motion on the GLES display path"]
fn gles_snap_picker_animates_its_destination() {
    let mut canvas = super::background::Canvas::new((200, 120), 1., Transform::Normal);
    assert_snap_picker_pixels(|server, output| {
        let (pixels, changed, _) = canvas.render_on(server, Some(output), (0, 0).into());
        (pixels, changed)
    });
}

fn assert_snap_picker_pixels(
    mut draw: impl FnMut(&WaylandServer, &smithay::output::WeakOutput) -> (Vec<u32>, bool),
) {
    use crate::wayland::{SnapCell, SnapPickerView};

    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            size: (200, 120).into(),
            location: (0, 0).into(),
            scale: 1.,
            transform: Transform::Normal,
            refresh_millihertz: 60_000,
        },
    );
    let output = server.output_identity().unwrap();
    let left = SnapCell {
        tile: Rectangle::new((62, 28).into(), (36, 36).into()),
        destination: Some(Rectangle::new((0, 20).into(), (100, 100).into())),
    };
    let right = SnapCell {
        tile: Rectangle::new((102, 28).into(), (36, 36).into()),
        destination: Some(Rectangle::new((100, 20).into(), (100, 100).into())),
    };
    let mut view = SnapPickerView {
        output: output.clone(),
        panel: Rectangle::new((58, 24).into(), (84, 44).into()),
        groups: vec![Rectangle::new((60, 26).into(), (80, 40).into())],
        cells: vec![left, right],
        selected: None,
        keyboard: false,
    };
    let desktop = draw(&server, &output).0;
    server.set_snap_picker(Some(view.clone()));
    let neutral = draw(&server, &output).0;
    view.selected = Some(1);
    server.set_snap_picker(Some(view.clone()));
    let (preview, changed) = draw(&server, &output);
    assert!(changed);
    let pixel = |x, y| (y * 200 + x) as usize;
    assert_ne!(preview[pixel(110, 42)], neutral[pixel(110, 42)]);
    assert_eq!(preview[pixel(72, 42)], neutral[pixel(72, 42)]);
    assert_ne!(preview[pixel(170, 90)], desktop[pixel(170, 90)]);
    assert_eq!(preview[pixel(20, 90)], desktop[pixel(20, 90)]);
    assert_eq!(preview[pixel(170, 10)], desktop[pixel(170, 10)]);
    assert!(!draw(&server, &output).1);
    server.set_snap_picker(None);
    assert_eq!(draw(&server, &output).0, desktop);

    server.enable_motion();
    view.selected = Some(0);
    server.set_snap_picker(Some(view.clone()));
    assert_eq!(draw(&server, &output).0, desktop);
    assert!(!server.advance_motion(Instant::now() + Duration::from_secs(1)));
    let left = draw(&server, &output).0;
    view.selected = Some(1);
    server.set_snap_picker(Some(view.clone()));
    let start = Instant::now();
    assert!(server.advance_motion(start + Duration::from_millis(32)));
    let between = draw(&server, &output).0;
    let crossing = pixel(110, 90);
    assert_eq!(left[crossing], desktop[crossing]);
    assert_ne!(between[crossing], desktop[crossing]);
    assert_eq!(between[pixel(170, 90)], desktop[pixel(170, 90)]);
    view.selected = Some(0);
    server.set_snap_picker(Some(view));
    assert_eq!(draw(&server, &output).0[crossing], between[crossing]);
    assert!(!server.advance_motion(start + Duration::from_secs(1)));
    assert_eq!(draw(&server, &output).0, left);
}

#[test]
fn window_tabs_reveal_on_hover_and_damage_the_highlight_on_selection() {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            size: (320, 180).into(),
            location: (0, 0).into(),
            scale: 1.,
            transform: Transform::Normal,
            refresh_millihertz: 60_000,
        },
    );
    let output = server.output_identity().unwrap();
    let mut client = TestClient::connect(&mut server);
    let first = Native::new(&client);
    let second = Native::new(&client);
    first.top.set_app_id("org.example.Editor".into());
    first.top.set_title("main.rs — afar".into());
    second.top.set_app_id("org.example.Editor".into());
    second.top.set_title("lib.rs — molon".into());
    let red = solid(&client, (230, 150), RED);
    let blue = solid(&client, (230, 150), BLUE);
    first.map(&mut client, &mut server, &red);
    second.map(&mut client, &mut server, &blue);
    let first = first.id(&server, &client);
    let second = second.id(&server, &client);
    let geometry = Rectangle::new((80, 15).into(), (230, 150).into());
    let members: Vec<_> = [&first, &second]
        .into_iter()
        .map(|id| {
            server.place_window(id, geometry.loc);
            server.window(id).unwrap().mapping().unwrap()
        })
        .collect();
    server
        .arrange_output_windows(&output, |_| {
            members
                .iter()
                .cloned()
                .map(|target| crate::wayland::WindowPlacement::Scrolling {
                    target,
                    geometry,
                    mode_origin: geometry.loc,
                })
                .collect()
        })
        .unwrap();
    server.set_window_tabs(
        &output,
        vec![crate::wayland::WindowTabGroup {
            members,
            selected: 0,
        }],
    );
    let mut canvas = Canvas::new((320, 180), (0, 0), 1.);
    let pixel = |x: usize, y: usize| y * 320 + x;

    // 1. Collapsed state: 6px luminous pill rail is visible in [70, 80), active tick brighter than inactive.
    let (collapsed, _, _) = canvas.render_on(&server, Some(&output));
    assert_eq!(collapsed[pixel(60, 80)], BLACK);
    assert_eq!(collapsed[pixel(295, 40)], RED);
    assert!(!collapsed.contains(&BLUE));
    assert_ne!(
        collapsed[pixel(75, 80)],
        BLACK,
        "active collapsed pill tick must render"
    );
    assert_ne!(
        collapsed[pixel(75, 103)],
        BLACK,
        "inactive collapsed pill tick must render"
    );
    assert!(
        (collapsed[pixel(75, 80)] >> 16) & 0xff > (collapsed[pixel(75, 103)] >> 16) & 0xff,
        "active tick must use brighter accent tint than inactive tick"
    );
    assert!(!canvas.render_on(&server, Some(&output)).1);
    server.take_output_update();

    // 2. Hovering the rail opens the floating frosted drawer over the left edge while keeping right content visible.
    server.pointer_motion((75., 80.).into(), InputTime::now());
    assert!(server.take_output_update());
    let (expanded, changed, _) = canvas.render_on(&server, Some(&output));
    assert!(changed);
    assert_eq!(expanded[pixel(295, 40)], RED);
    assert_ne!(
        expanded[pixel(130, 85)],
        RED,
        "floating drawer must composite above the left side of the window"
    );
    assert!(!expanded.contains(&BLUE));
    assert!(!canvas.render_on(&server, Some(&output)).1);

    // 3. Moving eastward inside the open drawer keeps it open and allows scroll-wheel tab switching.
    server.pointer_motion((140., 112.).into(), InputTime::now());
    server.pointer_axis(
        smithay::input::pointer::AxisFrame::new(InputTime::now())
            .value(smithay::backend::input::Axis::Vertical, 15.0),
    );
    assert_eq!(server.keyboard_focus(), Some(&second));
    let (after_wheel, changed, _) = canvas.render_on(&server, Some(&output));
    assert!(changed);
    assert_eq!(after_wheel[pixel(295, 40)], BLUE);
    assert!(!after_wheel.contains(&RED));
    assert_ne!(
        after_wheel[pixel(130, 85)],
        BLUE,
        "drawer must stay open while cursor remains inside it"
    );
    assert!(!canvas.render_on(&server, Some(&output)).1);

    // 4. Leaving the drawer collapses back to the slim pill rail with the second tick now highlighted.
    server.take_output_update();
    server.pointer_motion((295., 40.).into(), InputTime::now());
    assert!(server.take_output_update());
    let (recollapsed, changed, _) = canvas.render_on(&server, Some(&output));
    assert!(changed);
    assert_eq!(recollapsed[pixel(130, 85)], BLUE);
    assert_eq!(recollapsed[pixel(295, 40)], BLUE);
    assert!(
        (recollapsed[pixel(75, 98)] >> 16) & 0xff > (recollapsed[pixel(75, 76)] >> 16) & 0xff,
        "second collapsed tick must now hold the active accent highlight"
    );
    assert!(!canvas.render_on(&server, Some(&output)).1);

    // 5. Keyboard focus switch with motion enabled triggers an animated drawer peek that settles cleanly.
    server.enable_motion();
    let t0 = std::time::Instant::now();
    assert!(server.set_keyboard_focus(Some(&first)));
    assert!(server.advance_motion(t0 + Duration::from_millis(90)));
    let (peeking, _, _) = canvas.render_on(&server, Some(&output));
    assert_ne!(
        peeking[pixel(130, 85)],
        RED,
        "keyboard tab switch must briefly peek the frosted drawer"
    );
    assert!(server.advance_motion(t0 + Duration::from_millis(1200)));
    assert!(!server.advance_motion(t0 + Duration::from_secs(3)));
    let (settled, _, _) = canvas.render_on(&server, Some(&output));
    assert_eq!(settled[pixel(130, 85)], RED);
    assert!(!canvas.render_on(&server, Some(&output)).1);
}

#[test]
fn window_tab_drawer_middle_click_closes_target_row_without_shifting_focus() {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            size: (320, 180).into(),
            location: (0, 0).into(),
            scale: 1.,
            transform: Transform::Normal,
            refresh_millihertz: 60_000,
        },
    );
    let output = server.output_identity().unwrap();
    let mut client = TestClient::connect(&mut server);
    let first_win = Native::new(&client);
    let second_win = Native::new(&client);
    first_win.top.set_app_id("org.example.Editor".into());
    first_win.top.set_title("main.rs — afar".into());
    second_win.top.set_app_id("org.example.Editor".into());
    second_win.top.set_title("lib.rs — molon".into());
    let red = solid(&client, (230, 150), RED);
    let blue = solid(&client, (230, 150), BLUE);
    first_win.map(&mut client, &mut server, &red);
    second_win.map(&mut client, &mut server, &blue);
    let first = first_win.id(&server, &client);
    let second = second_win.id(&server, &client);
    let geometry = Rectangle::new((80, 15).into(), (230, 150).into());
    let members: Vec<_> = [&first, &second]
        .into_iter()
        .map(|id| {
            server.place_window(id, geometry.loc);
            server.window(id).unwrap().mapping().unwrap()
        })
        .collect();
    server
        .arrange_output_windows(&output, |_| {
            members
                .iter()
                .cloned()
                .map(|target| crate::wayland::WindowPlacement::Scrolling {
                    target,
                    geometry,
                    mode_origin: geometry.loc,
                })
                .collect()
        })
        .unwrap();
    server.set_window_tabs(
        &output,
        vec![crate::wayland::WindowTabGroup {
            members,
            selected: 0,
        }],
    );
    assert!(server.set_keyboard_focus(Some(&first)));

    // Hover the collapsed rail to open the tab drawer, then move into the drawer header padding.
    server.pointer_motion((75., 80.).into(), InputTime::now());
    server.pointer_motion((120., 52.).into(), InputTime::now());
    assert!(server.window_tab_press(0x112));
    client.sync(&mut server);
    assert_eq!(first_win.events.lock().unwrap().closes, 0);
    assert_eq!(second_win.events.lock().unwrap().closes, 0);

    // Middle-click row 1 (`second`) inside the expanded drawer: requests Close on `second`
    // without switching focus away from `first`.
    server.pointer_motion((120., 118.).into(), InputTime::now());
    assert!(server.window_tab_press(0x112));
    client.sync(&mut server);
    assert_eq!(first_win.events.lock().unwrap().closes, 0);
    assert_eq!(second_win.events.lock().unwrap().closes, 1);
    assert_eq!(server.keyboard_focus(), Some(&first));
}

#[test]
fn switcher_renders_real_pixels_for_minimized_and_offscreen_windows() {
    let mut canvas = Canvas::new((800, 500), (100, -40), 1.25);
    assert_switcher_pixels(false, |server, output| {
        let (pixels, changed, _) = canvas.render_on(server, Some(output));
        (pixels, changed)
    });
}

#[test]
fn switcher_animates_previews_and_keeps_a_retargeted_highlight_continuous() {
    let mut canvas = Canvas::new((800, 500), (100, -40), 1.25);
    assert_switcher_pixels(true, |server, output| {
        let (pixels, changed, _) = canvas.render_on(server, Some(output));
        (pixels, changed)
    });
}

#[test]
#[ignore = "requires AFAR_BLUR_RENDER_NODE; verifies switcher pixels on the GLES display path"]
fn gles_switcher_renders_real_pixels_for_minimized_and_offscreen_windows() {
    let mut canvas = super::background::Canvas::new((800, 500), 1.25, Transform::Normal);
    assert_switcher_pixels(true, |server, output| {
        let (pixels, changed, _) = canvas.render_on(server, Some(output), (100, -40).into());
        (pixels, changed)
    });
}

fn assert_switcher_pixels(
    animated: bool,
    mut draw: impl FnMut(&WaylandServer, &smithay::output::WeakOutput) -> (Vec<u32>, bool),
) {
    let mut server = WaylandServer::new().unwrap();
    let configuration = OutputConfiguration {
        size: (800, 500).into(),
        location: (100, -40).into(),
        scale: 1.25,
        transform: Transform::Normal,
        refresh_millihertz: 60_000,
    };
    server.publish_output(OutputDescription::nested(), configuration);
    let output = server.output_identity().unwrap();
    let mut app = TestClient::connect(&mut server);
    let red = Native::new(&app);
    let green = Native::new(&app);
    let red_buffer = solid(&app, (200, 100), RED);
    let green_buffer = solid(&app, (120, 100), GREEN);
    red.map(&mut app, &mut server, &red_buffer);
    green.map(&mut app, &mut server, &green_buffer);
    let red_id = red.id(&server, &app);
    let green_id = green.id(&server, &app);
    assert!(server.place_window(&red_id, (100, -40).into()));
    assert!(server.place_window(&green_id, (4200, 0).into()));
    assert!(server.set_window_minimized(&red_id, true));
    let mappings = [&red_id, &green_id].map(|id| server.window(id).unwrap().mapping().unwrap());
    let (desktop, _) = draw(&server, &output);
    assert!(!desktop.contains(&RED) && !desktop.contains(&GREEN));

    if animated {
        server.enable_motion();
    }
    server.show_window_switcher(&output, &mappings, 1, true);
    if animated {
        let start = Instant::now();
        assert_eq!(draw(&server, &output).0, desktop);
        assert!(server.advance_motion(start + Duration::from_millis(25)));
        let (entering, changed) = draw(&server, &output);
        assert!(changed && entering != desktop && !entering.contains(&RED));
        assert!(!server.advance_motion(start + Duration::from_secs(1)));
    }
    let (pixels, changed) = draw(&server, &output);
    assert!(changed);
    assert!(pixels.contains(&RED));
    let green_pixel = pixels.iter().position(|pixel| *pixel == GREEN).unwrap();
    assert!(!draw(&server, &output).1);

    let point = (
        100.0 + (green_pixel % 800) as f64 / 1.25,
        -40.0 + (green_pixel / 800) as f64 / 1.25,
    );
    server.pointer_motion(point.into(), smithay::backend::input::InputTime::now());
    assert!(server.window_switcher_press(0x110));
    assert_eq!(
        server.take_window_switcher_press(),
        Some(mappings[1].clone())
    );

    if animated {
        server.show_window_switcher(&output, &mappings, 0, true);
        let start = Instant::now();
        assert_eq!(draw(&server, &output).0, pixels);
        assert!(server.advance_motion(start + Duration::from_millis(30)));
        let moving = draw(&server, &output).0;
        assert_ne!(moving, pixels);
        server.show_window_switcher(&output, &mappings, 1, true);
        assert_eq!(draw(&server, &output).0, moving);
        assert!(!server.advance_motion(start + Duration::from_secs(1)));
        assert_eq!(draw(&server, &output).0, pixels);
        assert!(!draw(&server, &output).1);
    }

    let blue_buffer = solid(&app, (200, 100), BLUE);
    blue_buffer.attach(&red.surface);
    red.surface.commit();
    app.sync(&mut server);
    let (pixels, changed) = draw(&server, &output);
    assert!(changed && pixels.contains(&BLUE) && !pixels.contains(&RED));
    assert!(server.window(&red_id).unwrap().is_minimized());
    assert!(server.hide_window_switcher());
    assert!(!server.window_switcher_press(0x110));
    if animated {
        let start = Instant::now();
        assert!(server.advance_motion(start + Duration::from_millis(30)));
        let leaving = draw(&server, &output).0;
        assert!(leaving != desktop && leaving != pixels);
        server.show_window_switcher(&output, &mappings, 1, true);
        assert_eq!(draw(&server, &output).0, leaving);
        assert!(server.hide_window_switcher());
        assert!(!server.advance_motion(start + Duration::from_secs(1)));
    }
    let (restored, changed) = draw(&server, &output);
    assert!(changed && restored == desktop);
    assert!(!draw(&server, &output).1);
}

#[test]
fn snap_assist_and_divider_render_real_pixels_without_idle_damage() {
    use crate::wayland::{DividerAxis, SnapAssistView, SnapDivider, SnapDividerView};

    let mut canvas = Canvas::new((600, 400), (0, 0), 1.0);
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            size: (600, 400).into(),
            location: (0, 0).into(),
            scale: 1.0,
            transform: Transform::Normal,
            refresh_millihertz: 60_000,
        },
    );
    let output = server.output_identity().unwrap();
    let mut app = TestClient::connect(&mut server);
    let snapped = Native::new(&app);
    let candidate = Native::new(&app);
    let red_buffer = solid(&app, (300, 400), RED);
    let green_buffer = solid(&app, (160, 120), GREEN);
    snapped.top.set_title("Snapped".into());
    candidate.top.set_title("Candidate".into());
    snapped.map(&mut app, &mut server, &red_buffer);
    candidate.map(&mut app, &mut server, &green_buffer);
    let snapped_id = snapped.id(&server, &app);
    let candidate_id = candidate.id(&server, &app);
    assert!(server.place_window(&snapped_id, (0, 0).into()));
    assert!(server.place_window(&candidate_id, (2400, 0).into()));
    let candidate_mapping = server.window(&candidate_id).unwrap().mapping().unwrap();

    let (baseline, _, _) = canvas.render_on(&server, Some(&output));
    assert!(!baseline.contains(&GREEN));

    assert!(server.set_snap_assist(Some(SnapAssistView {
        output: output.clone(),
        slot: Rectangle::new((300, 0).into(), (300, 400).into()),
        candidates: vec![candidate_mapping],
        selected: 0,
    })));
    let (assist_pixels, changed, _) = canvas.render_on(&server, Some(&output));
    assert!(changed && assist_pixels.contains(&GREEN));
    assert!(!canvas.render_on(&server, Some(&output)).1);

    assert!(server.set_snap_assist(None));
    assert!(server.set_snap_dividers(vec![SnapDividerView {
        output: output.clone(),
        dividers: vec![SnapDivider {
            hit: Rectangle::new((295, 0).into(), (10, 400).into()),
            axis: DividerAxis::Vertical,
            windows: vec![snapped_id],
        }],
    }]));
    server.pointer_motion(
        (300.0, 200.0).into(),
        smithay::backend::input::InputTime::now(),
    );
    let (divider_pixels, changed, _) = canvas.render_on(&server, Some(&output));
    assert!(changed && divider_pixels != baseline);
    assert!(!canvas.render_on(&server, Some(&output)).1);
}

pub(super) struct Canvas {
    renderer: PixmanRenderer,
    image: Image<'static, 'static>,
    output: OutputCompositor,
    origin: Point<i32, Logical>,
    scale: Scale<f64>,
    age: usize,
}

impl Canvas {
    pub(super) fn new(size: (i32, i32), origin: (i32, i32), scale: f64) -> Self {
        let mut renderer = PixmanRenderer::new().unwrap();
        renderer.upscale_filter(TextureFilter::Nearest).unwrap();
        renderer.downscale_filter(TextureFilter::Nearest).unwrap();
        let image = renderer
            .create_buffer(Fourcc::Argb8888, size.into())
            .unwrap();
        Self {
            renderer,
            image,
            output: OutputCompositor::new(OutputGeometry {
                size: size.into(),
                scale: scale.into(),
                transform: Transform::Normal,
            }),
            origin: origin.into(),
            scale: scale.into(),
            age: 0,
        }
    }

    pub(super) fn draw(&mut self, server: &WaylandServer) -> (Vec<u32>, bool) {
        let (pixels, changed, _) = self.render(server);
        (pixels, changed)
    }

    pub(super) fn draw_frame(&mut self, server: &mut WaylandServer) -> Vec<u32> {
        let (pixels, _, states) = self.render(server);
        let callbacks = server.capture_scene_frame_callbacks(None, &states);
        for callbacks in callbacks {
            server.send_frame_callbacks(
                callbacks,
                Duration::from_micros(smithay::backend::input::InputTime::now().micros()),
            );
        }
        server.flush().unwrap();
        pixels
    }

    pub(super) fn render(
        &mut self,
        server: &WaylandServer,
    ) -> (
        Vec<u32>,
        bool,
        smithay::backend::renderer::element::RenderElementStates,
    ) {
        self.render_on(server, None)
    }

    pub(super) fn render_on(
        &mut self,
        server: &WaylandServer,
        output: Option<&smithay::output::WeakOutput>,
    ) -> (
        Vec<u32>,
        bool,
        smithay::backend::renderer::element::RenderElementStates,
    ) {
        self.render_on_target(server, output, crate::wayland::RenderTarget::Display)
    }

    pub(super) fn render_on_target(
        &mut self,
        server: &WaylandServer,
        output: Option<&smithay::output::WeakOutput>,
        target_kind: crate::wayland::RenderTarget,
    ) -> (
        Vec<u32>,
        bool,
        smithay::backend::renderer::element::RenderElementStates,
    ) {
        let elements = server
            .scene_render_elements_for_target(
                &mut self.renderer,
                output,
                self.origin,
                self.scale,
                true,
                target_kind,
            )
            .unwrap();
        let mut target = self.renderer.bind(&mut self.image).unwrap();
        let result = self
            .output
            .render(
                &mut self.renderer,
                &mut target,
                self.age,
                &elements,
                Color32F::new(0.0, 0.0, 0.0, 1.0),
            )
            .unwrap();
        let changed = result.damage.is_some();
        result.sync.wait().unwrap();
        drop(target);
        self.age = 1;
        (
            read_pixels(&mut self.renderer, &mut self.image),
            changed,
            result.states,
        )
    }

    pub(super) fn draw_agent_space(
        &mut self,
        server: &WaylandServer,
        space: crate::wayland::SpaceId,
    ) -> (Vec<u32>, bool) {
        let elements = server
            .render_agent_space_elements(&mut self.renderer, space)
            .unwrap();
        let mut target = self.renderer.bind(&mut self.image).unwrap();
        let result = self
            .output
            .render(
                &mut self.renderer,
                &mut target,
                self.age,
                &elements,
                Color32F::new(0.0, 0.0, 0.0, 1.0),
            )
            .unwrap();
        let changed = result.damage.is_some();
        result.sync.wait().unwrap();
        drop(target);
        self.age = 1;
        (read_pixels(&mut self.renderer, &mut self.image), changed)
    }
}

pub(super) fn solid(client: &TestClient, size: (i32, i32), color: u32) -> TestBuffer {
    let buffer = client.buffer(size.0, size.1, wl_shm::Format::Xrgb8888);
    write_pixels(&buffer.file, 0, &vec![color; (size.0 * size.1) as usize]);
    buffer
}

#[test]
fn scene_callback_batches_exclude_hidden_late_and_retired_trees() {
    let mut server = WaylandServer::new().unwrap();
    let mut a = TestClient::connect(&mut server);
    let mut b = TestClient::connect(&mut server);
    let first = Native::new(&a);
    let second = Native::new(&b);
    let hidden = Native::new(&a);
    let image_a = solid(&a, (4, 1), RED);
    let image_b = solid(&b, (3, 1), BLUE);
    first.map(&mut a, &mut server, &image_a);
    second.map(&mut b, &mut server, &image_b);
    hidden.map(&mut a, &mut server, &image_a);
    let aid = first.id(&server, &a);
    let bid = second.id(&server, &b);
    let hid = hidden.id(&server, &a);
    server.place_window(&aid, (0, 0).into());
    server.place_window(&bid, (4, 0).into());
    let child = a.create_surface();
    let _sub = a.subsurface(&child, &first.surface);
    let child_image = solid(&a, (1, 1), GREEN);
    child_image.attach(&child);
    child.commit();
    first.surface.commit();
    a.sync(&mut server);
    let (pointer, pointer_events) = pointer::bind(&mut a, &mut server);
    server.pointer_motion((2., 0.).into(), smithay::backend::input::InputTime::now());
    a.sync(&mut server);
    let serial = pointer::take(&pointer_events)
        .into_iter()
        .find_map(|event| match event {
            pointer::Event::Enter(_, _, _, serial) => Some(serial),
            _ => None,
        })
        .unwrap();
    let cursor = a.create_surface();
    let cursor_image = solid(&a, (1, 1), WHITE);
    cursor_image.attach(&cursor);
    pointer.set_cursor(serial, Some(&cursor), 0, 0);
    let events = Arc::new(Mutex::new(Vec::new()));
    a.request_frame(&first.surface, 1, &events);
    a.request_frame(&child, 2, &events);
    a.request_frame(&cursor, 3, &events);
    b.request_frame(&second.surface, 4, &events);
    a.request_frame(&hidden.surface, 5, &events);
    child.commit();
    first.surface.commit();
    cursor.commit();
    second.surface.commit();
    hidden.surface.commit();
    a.sync(&mut server);
    b.sync(&mut server);
    let mut canvas = Canvas::new((8, 2), (0, 0), 1.0);
    let (_, _, states) = canvas.render(&server);
    let batch = server.capture_scene_frame_callbacks(None, &states);
    a.request_frame(&first.surface, 6, &events);
    first.surface.commit();
    second.surface.attach(None, 0, 0);
    second.surface.commit();
    a.sync(&mut server);
    b.sync(&mut server);
    let sent: usize = batch
        .into_iter()
        .map(|callbacks| server.send_frame_callbacks(callbacks, Duration::from_millis(10)))
        .sum();
    assert_eq!(sent, 3);
    a.sync(&mut server);
    b.sync(&mut server);
    events.lock().unwrap().sort_unstable();
    assert_eq!(*events.lock().unwrap(), [(1, 10), (2, 10), (3, 10)]);
    server.place_window(&hid, (5, 0).into());
    canvas.draw_frame(&mut server);
    a.sync(&mut server);
    let mut sequences: Vec<_> = events
        .lock()
        .unwrap()
        .iter()
        .map(|(sequence, _)| *sequence)
        .collect();
    sequences.sort_unstable();
    assert_eq!(sequences, [1, 2, 3, 5, 6]);
}

fn order(server: &WaylandServer) -> Vec<WindowId> {
    server
        .stacked_windows()
        .map(|window| window.id().clone())
        .collect()
}

#[test]
fn always_on_top_preserves_focus_and_keeps_dialogs_above_their_parent() {
    use crate::wayland::{OperationOutcome, WindowOperation};

    let mut server = WaylandServer::new().unwrap();
    mode::output(&mut server, (20, 16), 1., (0, 0));
    let mut client = TestClient::connect(&mut server);
    let parent = Native::new(&client);
    let dialog = Native::new(&client);
    let cover = Native::new(&client);
    let red = solid(&client, (10, 8), RED);
    let green = solid(&client, (4, 4), GREEN);
    let blue = solid(&client, (10, 8), BLUE);
    parent.map(&mut client, &mut server, &red);
    dialog.top.set_parent(Some(&parent.top));
    dialog.map(&mut client, &mut server, &green);
    cover.map(&mut client, &mut server, &blue);
    let parent_id = parent.id(&server, &client);
    let dialog_id = dialog.id(&server, &client);
    let cover_id = cover.id(&server, &client);
    server.place_window(&parent_id, (1, 1).into());
    server.place_window(&dialog_id, (3, 3).into());
    server.place_window(&cover_id, (1, 1).into());
    server.activate_window(&cover_id);
    let mut canvas = Canvas::new((20, 16), (0, 0), 1.);
    assert_eq!(canvas.draw(&server).0[4 * 20 + 4], BLUE);

    assert_eq!(
        server.execute_window_operation(&dialog_id, WindowOperation::SetAlwaysOnTop(None)),
        Ok(OperationOutcome::Applied),
    );
    assert_eq!(server.keyboard_focus(), Some(&cover_id));
    assert!(server.window_always_on_top(&parent_id));
    assert!(server.window_always_on_top(&dialog_id));
    let hit = |server: &WaylandServer| server.window_under((4.5, 4.5).into()).unwrap().window;
    assert_eq!(hit(&server), dialog_id);
    let pixels = canvas.draw(&server).0;
    assert_eq!(pixels[2 * 20 + 2], RED);
    assert_eq!(pixels[4 * 20 + 4], GREEN);

    server.set_window_minimized(&parent_id, true);
    assert_eq!(hit(&server), cover_id);
    assert!(server.window_always_on_top(&dialog_id));
    server.set_window_minimized(&parent_id, false);
    assert_eq!(hit(&server), dialog_id);

    let target = server.window(&parent_id).unwrap().mapping().unwrap();
    server
        .arrange_windows(|_| {
            vec![WindowPlacement::Scrolling {
                target: target.clone(),
                geometry: Rectangle::new((1, 1).into(), (10, 8).into()),
                mode_origin: (1, 1).into(),
            }]
        })
        .unwrap();
    assert_eq!(hit(&server), cover_id);
    assert!(server.window_always_on_top(&parent_id));
    server
        .arrange_windows(|_| vec![WindowPlacement::RestoreFloating { target }])
        .unwrap();
    assert_eq!(hit(&server), dialog_id);

    dialog.top.set_parent(None);
    client.sync(&mut server);
    assert!(!server.window_always_on_top(&dialog_id));
    assert_eq!(hit(&server), parent_id);
    parent.surface.attach(None, 0, 0);
    parent.surface.commit();
    client.sync(&mut server);
    let serial = parent.initial(&mut client, &mut server);
    parent.xdg.ack_configure(serial);
    red.attach(&parent.surface);
    parent.surface.commit();
    client.sync(&mut server);
    server.place_window(&parent_id, (1, 1).into());
    assert!(!server.window_always_on_top(&parent_id));
}

#[test]
fn floating_above_tiled_respects_pinned_fullscreen_and_layout_toggle() {
    use crate::wayland::{OperationOutcome, WindowOperation};

    let mut server = WaylandServer::new().unwrap();
    mode::output(&mut server, (20, 16), 1., (0, 0));
    let mut client = TestClient::connect(&mut server);
    let tiled = Native::new(&client);
    let float_low = Native::new(&client);
    let float_high = Native::new(&client);
    let pinned = Native::new(&client);
    let blue = solid(&client, (20, 16), BLUE);
    let red = solid(&client, (10, 8), RED);
    let green = solid(&client, (6, 4), GREEN);
    let white = solid(&client, (4, 4), WHITE);
    tiled.map(&mut client, &mut server, &blue);
    float_low.map(&mut client, &mut server, &red);
    float_high.map(&mut client, &mut server, &green);
    pinned.map(&mut client, &mut server, &white);

    let tiled_id = tiled.id(&server, &client);
    let float_low_id = float_low.id(&server, &client);
    let float_high_id = float_high.id(&server, &client);
    let pinned_id = pinned.id(&server, &client);
    server.place_window(&tiled_id, (0, 0).into());
    let tiled_target = server.window(&tiled_id).unwrap().mapping().unwrap();
    server
        .arrange_windows(|_| {
            vec![WindowPlacement::Scrolling {
                target: tiled_target,
                geometry: Rectangle::new((0, 0).into(), (20, 16).into()),
                mode_origin: (0, 0).into(),
            }]
        })
        .unwrap();
    server.place_window(&float_low_id, (2, 2).into());
    server.place_window(&float_high_id, (4, 4).into());
    server.place_window(&pinned_id, (5, 5).into());
    assert_eq!(
        server.execute_window_operation(&pinned_id, WindowOperation::SetAlwaysOnTop(Some(true))),
        Ok(OperationOutcome::Applied),
    );

    server.set_floating_above_tiled(true);
    assert!(!server.window_always_on_top(&float_low_id));
    assert!(!server.window_always_on_top(&float_high_id));

    server.activate_window(&tiled_id);
    assert_eq!(server.keyboard_focus(), Some(&tiled_id));
    let hit = |server: &WaylandServer, x: f64, y: f64| {
        server.window_under((x, y).into()).unwrap().window
    };
    assert_eq!(hit(&server, 2.5, 2.5), float_low_id);
    assert_eq!(hit(&server, 4.5, 4.5), float_high_id);
    assert_eq!(hit(&server, 5.5, 5.5), pinned_id);
    let mut canvas = Canvas::new((20, 16), (0, 0), 1.);
    let pixels = canvas.draw(&server).0;
    assert_eq!(pixels[2 * 20 + 2], RED);
    assert_eq!(pixels[4 * 20 + 4], GREEN);
    assert_eq!(pixels[5 * 20 + 5], WHITE);

    // Raising one regular floating window places it above another, still below pinned.
    server.activate_window(&float_low_id);
    assert_eq!(hit(&server, 4.5, 4.5), float_low_id);
    assert_eq!(hit(&server, 5.5, 5.5), pinned_id);
    let pixels = canvas.draw(&server).0;
    assert_eq!(pixels[4 * 20 + 4], RED);
    assert_eq!(pixels[5 * 20 + 5], WHITE);

    // Foreground fullscreen on the output suppresses both regular and pinned floating promotion.
    server.activate_window(&float_high_id);
    tiled.top.set_fullscreen(None);
    client.sync(&mut server);
    tiled
        .xdg
        .ack_configure(*tiled.events.lock().unwrap().serials.last().unwrap());
    tiled.surface.commit();
    client.sync(&mut server);
    server.activate_window(&tiled_id);
    assert_eq!(hit(&server, 5.5, 5.5), tiled_id);
    assert_eq!(canvas.draw(&server).0[5 * 20 + 5], BLUE);

    tiled.top.unset_fullscreen();
    client.sync(&mut server);
    tiled
        .xdg
        .ack_configure(*tiled.events.lock().unwrap().serials.last().unwrap());
    tiled.surface.commit();
    client.sync(&mut server);
    assert_eq!(hit(&server, 2.5, 2.5), float_low_id);
    assert_eq!(hit(&server, 4.5, 4.5), float_high_id);
    assert_eq!(hit(&server, 5.5, 5.5), pinned_id);

    // Disabling floating promotion restores normal stacking for unpinned windows while keeping pinned on top.
    server.set_floating_above_tiled(false);
    server.activate_window(&tiled_id);
    assert_eq!(hit(&server, 2.5, 2.5), tiled_id);
    assert_eq!(hit(&server, 4.5, 4.5), tiled_id);
    assert_eq!(hit(&server, 5.5, 5.5), pinned_id);
    let pixels = canvas.draw(&server).0;
    assert_eq!(pixels[2 * 20 + 2], BLUE);
    assert_eq!(pixels[4 * 20 + 4], BLUE);
    assert_eq!(pixels[5 * 20 + 5], WHITE);
}

#[test]
fn placement_stacking_damage_and_lifecycle_agree_for_overlapping_clients() {
    let mut server = WaylandServer::new().unwrap();
    let mut first = TestClient::connect(&mut server);
    let mut second = TestClient::connect(&mut server);
    let red = Native::new(&first);
    let blue = Native::new(&second);
    let red_buffer = solid(&first, (3, 1), RED);
    let blue_buffer = solid(&second, (2, 1), BLUE);
    red.map(&mut first, &mut server, &red_buffer);
    blue.map(&mut second, &mut server, &blue_buffer);
    let red_id = red.id(&server, &first);
    let blue_id = blue.id(&server, &second);
    let mut canvas = Canvas::new((5, 1), (0, 0), 1.0);
    assert_eq!(canvas.draw(&server).0, [BLACK; 5]);
    assert!(server.window_under((1.5, 0.5).into()).is_none());
    assert!(server.place_window(&red_id, (0, 0).into()));
    assert!(server.place_window(&blue_id, (1, 0).into()));
    assert_eq!(canvas.draw(&server).0, [RED, BLUE, BLUE, BLACK, BLACK]);
    let hit = server.window_under((1.25, 0.5).into()).unwrap();
    assert_eq!(hit.window, blue_id);
    assert_eq!(hit.position, (0.25, 0.5).into());
    assert!(server.raise_window(&red_id));
    assert_eq!(canvas.draw(&server).0, [RED, RED, RED, BLACK, BLACK]);
    assert_eq!(
        server.window_under((1.25, 0.5).into()).unwrap().window,
        red_id
    );
    assert!(server.place_window(&red_id, (2, 0).into()));
    assert_eq!(order(&server), [red_id.clone(), blue_id.clone()]);
    assert_eq!(canvas.draw(&server).0, [BLACK, BLUE, RED, RED, RED]);
    assert_eq!(
        server.window_under((1.25, 0.5).into()).unwrap().window,
        blue_id
    );
    assert_eq!(
        server.window_under((2.25, 0.5).into()).unwrap().window,
        red_id
    );
    server.take_output_update();
    assert!(!server.place_window(&red_id, (2, 0).into()));
    assert!(!server.raise_window(&red_id));
    assert!(!server.take_output_update());
    assert!(!canvas.draw(&server).1);

    first.disconnect(&mut server);
    assert!(!server.place_window(&red_id, (0, 0).into()));
    assert!(!server.raise_window(&red_id));
    assert_eq!(canvas.draw(&server).0, [BLACK, BLUE, BLUE, BLACK, BLACK]);
    blue.surface.attach(None, 0, 0);
    blue.surface.commit();
    second.sync(&mut server);
    assert!(order(&server).is_empty());
    assert!(!server.place_window(&blue_id, (0, 0).into()));
    assert_eq!(canvas.draw(&server).0, [BLACK; 5]);
    blue.map(&mut second, &mut server, &blue_buffer);
    assert_eq!(canvas.draw(&server).0, [BLACK; 5]);
    assert!(server.place_window(&blue_id, (0, 0).into()));
    assert_eq!(canvas.draw(&server).0, [BLUE, BLUE, BLACK, BLACK, BLACK]);
    blue.top.destroy();
    second.sync(&mut server);
    assert_eq!(canvas.draw(&server).0, [BLACK; 5]);
    assert!(order(&server).is_empty());
    server.shutdown().unwrap();
    assert!(order(&server).is_empty());
}

#[test]
fn raising_and_late_placement_preserve_transient_ancestor_order() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let grand = Native::new(&client);
    let parent = Native::new(&client);
    let child = Native::new(&client);
    let other = Native::new(&client);
    let grand_buffer = solid(&client, (3, 1), RED);
    let parent_buffer = solid(&client, (2, 1), BLUE);
    let child_buffer = solid(&client, (1, 1), GREEN);
    let other_buffer = solid(&client, (4, 1), WHITE);
    grand.map(&mut client, &mut server, &grand_buffer);
    parent.map(&mut client, &mut server, &parent_buffer);
    child.map(&mut client, &mut server, &child_buffer);
    other.map(&mut client, &mut server, &other_buffer);
    let g = grand.id(&server, &client);
    let p = parent.id(&server, &client);
    let c = child.id(&server, &client);
    let o = other.id(&server, &client);
    parent.top.set_parent(Some(&grand.top));
    child.top.set_parent(Some(&parent.top));
    client.sync(&mut server);
    for id in [&c, &g, &o, &p] {
        server.place_window(id, (0, 0).into());
    }
    assert_eq!(order(&server), [c.clone(), p.clone(), o.clone(), g.clone()]);
    let mut canvas = Canvas::new((4, 1), (0, 0), 1.0);
    assert_eq!(canvas.draw(&server).0, [GREEN, BLUE, WHITE, WHITE]);
    assert!(server.raise_window(&g));
    assert_eq!(order(&server), [c.clone(), p.clone(), g.clone(), o.clone()]);
    assert_eq!(canvas.draw(&server).0, [GREEN, BLUE, RED, WHITE]);
    other.top.set_parent(Some(&grand.top));
    client.sync(&mut server);
    assert_eq!(order(&server), [o.clone(), c.clone(), p.clone(), g.clone()]);
    assert_eq!(canvas.draw(&server).0, [WHITE; 4]);
    assert!(server.raise_window(&p));
    assert_eq!(canvas.draw(&server).0, [GREEN, BLUE, WHITE, WHITE]);
    parent.surface.attach(None, 0, 0);
    parent.surface.commit();
    client.sync(&mut server);
    assert_eq!(server.window(&c).unwrap().parent(), Some(&g));
    assert_eq!(server.window(&c).unwrap().location(), Some((0, 0).into()));
    assert_eq!(order(&server), [c.clone(), o.clone(), g.clone()]);
    assert_eq!(canvas.draw(&server).0, [GREEN, WHITE, WHITE, WHITE]);
    grand.top.destroy();
    client.sync(&mut server);
    assert!(server.window(&c).unwrap().parent().is_none());
    assert!(server.window(&o).unwrap().parent().is_none());
    assert_eq!(order(&server), [c, o]);
}

#[test]
fn input_regions_and_subsurface_order_use_the_same_geometry_origin_as_rendering() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let native = Native::new(&client);
    let child = client.create_surface();
    let role = client.subsurface(&child, &native.surface);
    role.set_position(-1, 1);
    let root_buffer = solid(&client, (3, 2), RED);
    let child_buffer = solid(&client, (2, 1), BLUE);
    child_buffer.attach(&child);
    child.commit();
    native.xdg.set_window_geometry(1, 0, 1, 2);
    native.map(&mut client, &mut server, &root_buffer);
    let id = native.id(&server, &client);
    let root_id = server.window(&id).unwrap().surface_id().clone();
    let child_id = client.server_surface(&server, &child).id();
    server.place_window(&id, (10, 5).into());
    let hit = server.window_under((8.5, 6.5).into()).unwrap();
    assert_eq!(hit.surface, child_id);
    assert_eq!(hit.position, (0.5, 0.5).into());
    let hit = server.window_under((9.5, 5.5).into()).unwrap();
    assert_eq!(hit.surface, root_id);
    assert_eq!(hit.position, (0.5, 0.5).into());
    let mut canvas = Canvas::new((4, 2), (8, 5), 1.0);
    assert_eq!(
        canvas.draw(&server).0,
        [BLACK, RED, RED, RED, BLUE, BLUE, RED, RED]
    );
    let region = client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_region(&client.queue.handle(), ());
    region.add(1, 0, 1, 2);
    native.surface.set_input_region(Some(&region));
    native.surface.commit();
    client.sync(&mut server);
    assert!(server.window_under((9.5, 5.5).into()).is_none());
    assert_eq!(
        server.window_under((10.5, 5.5).into()).unwrap().surface,
        root_id
    );
    region.subtract(1, 0, 1, 2);
    child.set_input_region(Some(&region));
    child.commit();
    client.sync(&mut server);
    assert_eq!(
        server.window_under((8.5, 6.5).into()).unwrap().surface,
        child_id
    );
    native.surface.commit();
    client.sync(&mut server);
    assert!(server.window_under((8.5, 6.5).into()).is_none());
    assert!(
        !canvas.draw(&server).1,
        "input-only commits must not repaint pixels"
    );
    child.set_input_region(None);
    child.commit();
    role.set_position(1, 0);
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(
        server.window_under((10.5, 5.5).into()).unwrap().surface,
        child_id
    );
    role.place_below(&native.surface);
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(
        server.window_under((10.5, 5.5).into()).unwrap().surface,
        root_id
    );
    assert_eq!(
        server.window_under((11.5, 5.5).into()).unwrap().surface,
        child_id
    );
}

#[test]
fn geometry_clamping_buffer_transform_and_fractional_output_scale_share_coordinates() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let native = Native::new(&client);
    let buffer = solid(&client, (4, 2), RED);
    native.surface.set_buffer_scale(2);
    native.surface.set_buffer_transform(ClientTransform::_90);
    native.xdg.set_window_geometry(0, 1, 4, 4);
    native.map(&mut client, &mut server, &buffer);
    let id = native.id(&server, &client);
    assert_eq!(
        server.window(&id).unwrap().geometry(),
        Some(Rectangle::new((0, 1).into(), (1, 1).into()))
    );
    server.place_window(&id, (-2, -3).into());
    let hit = server.window_under((-1.75, -3.75).into()).unwrap();
    assert_eq!(hit.position, (0.25, 0.25).into());
    assert!(server.window_under((-1.0, -3.0).into()).is_none());
    let mut canvas = Canvas::new((8, 8), (-4, -6), 1.5);
    let (pixels, _) = canvas.draw(&server);
    let mut expected = vec![BLACK; 64];
    for row in 3..6 {
        expected[row * 8 + 3..row * 8 + 5].fill(RED);
    }
    assert_eq!(pixels, expected);
    server.place_window(&id, (i32::MIN, i32::MIN).into());
    assert_eq!(
        server
            .window_under((f64::from(i32::MIN) + 0.25, f64::from(i32::MIN) - 0.75).into())
            .unwrap()
            .position,
        (0.25, 0.25).into()
    );
    server.place_window(&id, (-2, -3).into());
    native.xdg.set_window_geometry(0, 0, 1, 1);
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(
        server.window(&id).unwrap().location(),
        Some((-2, -3).into())
    );
    assert_eq!(
        server.window_under((-1.75, -2.75).into()).unwrap().position,
        (0.25, 0.25).into()
    );
    assert!(server.window_under((-1.75, -3.75).into()).is_none());
}

#[test]
fn window_overview_renders_grid_preview_and_restores_desktop_when_cleared() {
    let mut canvas = Canvas::new((320, 200), (0, 0), 1.);
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            size: (320, 200).into(),
            location: (0, 0).into(),
            scale: 1.,
            transform: Transform::Normal,
            refresh_millihertz: 60_000,
        },
    );
    let output = server.output_identity().unwrap();
    let mut client = TestClient::connect(&mut server);

    let first = Native::new(&client);
    let red_buf = solid(&client, (40, 20), RED);
    first.map(&mut client, &mut server, &red_buf);
    let w1 = first.id(&server, &client);
    server.place_window(&w1, (400, 0).into());

    let second = Native::new(&client);
    let blue_buf = solid(&client, (20, 40), BLUE);
    second.map(&mut client, &mut server, &blue_buf);
    let w2 = second.id(&server, &client);
    server.place_window(&w2, (4200, 0).into());

    let mappings = [&w1, &w2].map(|id| server.window(id).unwrap().mapping().unwrap());
    let (desktop, _) = canvas.draw(&server);
    assert!(!desktop.contains(&RED) && !desktop.contains(&BLUE));

    server.show_window_overview(&output, &mappings, 0, "red");
    assert!(server.window_overview_visible());
    assert_eq!(server.window_overview_grid_columns(), 2);

    let (overview_pixels, changed, _) = canvas.render_on(&server, Some(&output));
    assert!(changed);
    assert_ne!(overview_pixels, desktop);
    assert!(overview_pixels.contains(&RED));
    assert!(overview_pixels.contains(&BLUE));

    server.clear_window_overview();
    assert!(!server.window_overview_visible());
    assert_eq!(canvas.render_on(&server, Some(&output)).0, desktop);
}

#[test]
fn owner_placement_changes_wake_the_output_source_without_client_requests() {
    use smithay::reexports::calloop::{Dispatcher, EventLoop, PostAction};
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let native = Native::new(&client);
    let buffer = pixels(&client, 1);
    native.map(&mut client, &mut server, &buffer);
    let id = native.id(&server, &client);
    server.take_output_update();
    let mut event_loop = EventLoop::<Vec<WaylandEvent>>::try_new().unwrap();
    let dispatcher = Dispatcher::new(
        WaylandSource::new(server).unwrap(),
        |event, _, updates: &mut Vec<_>| {
            updates.push(event);
            Ok(PostAction::Continue)
        },
    );
    event_loop
        .handle()
        .register_dispatcher(dispatcher.clone())
        .unwrap();
    let mut updates = Vec::new();
    dispatcher
        .as_source_mut()
        .server_mut()
        .place_window(&id, (0, 0).into());
    event_loop.dispatch(Duration::ZERO, &mut updates).unwrap();
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].requests, 0);
    assert!(updates[0].output_update);
    updates.clear();
    dispatcher
        .as_source_mut()
        .server_mut()
        .place_window(&id, (3, 2).into());
    event_loop.dispatch(Duration::ZERO, &mut updates).unwrap();
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].requests, 0);
    updates.clear();
    dispatcher
        .as_source_mut()
        .server_mut()
        .place_window(&id, (3, 2).into());
    event_loop.dispatch(Duration::ZERO, &mut updates).unwrap();
    assert!(updates.is_empty());
}
