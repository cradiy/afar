use super::*;
use afar_core::wayland::{Appearance, WindowId};

fn window(
    client: &mut Client,
    server: &mut WaylandServer,
    position: (i32, i32),
    color: u32,
) -> (wl_surface::WlSurface, WindowId) {
    let surface = client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&client.queue.handle(), ());
    let xdg =
        client
            .probe
            .xdg
            .as_ref()
            .unwrap()
            .get_xdg_surface(&surface, &client.queue.handle(), ());
    let _top = xdg.get_toplevel(&client.queue.handle(), ());
    surface.commit();
    client.sync(server);
    xdg.ack_configure(*client.probe.configures.last().unwrap());
    let buffer = input_method::bitmap(client, (40, 32), color);
    surface.attach(Some(&buffer), 0, 0);
    surface.commit();
    client.sync(server);
    let owner = server
        .windows()
        .find(|window| {
            server
                .surface(window.surface_id())
                .unwrap()
                .id()
                .protocol_id()
                == surface.id().protocol_id()
        })
        .unwrap()
        .id()
        .clone();
    server.place_window(&owner, position.into());
    (surface, owner)
}

fn draw(
    renderer: &mut GlesRenderer,
    image: &mut GlesTexture,
    output: &mut OutputCompositor,
    server: &WaylandServer,
    scale: f64,
    age: usize,
) -> (Vec<u8>, bool) {
    let elements = server
        .scene_render_elements(renderer, None, (3, 5).into(), scale.into())
        .unwrap();
    let mut target = renderer.bind(image).unwrap();
    let result = output
        .render(
            renderer,
            &mut target,
            age,
            &elements,
            Color32F::new(0., 0., 0., 1.),
        )
        .unwrap();
    let changed = result.damage.is_some();
    result.sync.wait().unwrap();
    let size = (image_size(scale), image_size(scale)).into();
    let mapping = renderer
        .copy_framebuffer(&target, Rectangle::from_size(size), Fourcc::Abgr8888)
        .unwrap();
    (renderer.map_texture(&mapping).unwrap().to_vec(), changed)
}

fn image_size(scale: f64) -> i32 {
    (128. * scale) as i32
}

pub(super) fn check(renderer: &mut GlesRenderer) {
    let mut server = WaylandServer::new().unwrap();
    let style = Appearance {
        corner_radius: 8,
        focus_width: 3,
        focus_color: [196. / 255., 155. / 255., 1., 1.],
    };
    server.set_appearance(style);
    let mut client = Client::connect(&mut server);
    let (first, a) = window(&mut client, &mut server, (12, 12), 0xffff0000);
    let (_second, b) = window(&mut client, &mut server, (62, 12), 0xff00ff00);
    for scale in [1., 1.5] {
        for transform in [
            Transform::Normal,
            Transform::_90,
            Transform::_180,
            Transform::_270,
            Transform::Flipped,
            Transform::Flipped90,
            Transform::Flipped180,
            Transform::Flipped270,
        ] {
            let size: smithay::utils::Size<i32, Physical> =
                (image_size(scale), image_size(scale)).into();
            let mut image = renderer
                .create_buffer(Fourcc::Abgr8888, (size.w, size.h).into())
                .unwrap();
            let mut output = OutputCompositor::new(OutputGeometry {
                size,
                scale: scale.into(),
                transform,
            });
            let at = |pixels: &[u8], x: f64, y: f64| {
                let rect = Rectangle::new(
                    (
                        ((x - 3.) * scale).floor() as i32,
                        ((y - 5.) * scale).floor() as i32,
                    )
                        .into(),
                    (1, 1).into(),
                );
                let point = transform.invert().transform_rect_in(rect, &size).loc;
                let offset = ((point.y * image_size(scale) + point.x) * 4) as usize;
                pixels[offset..offset + 4].to_vec()
            };
            server.set_keyboard_focus(Some(&a));
            let (pixels, _) = draw(renderer, &mut image, &mut output, &server, scale, 0);
            assert_eq!(
                at(&pixels, 62.5, 12.5),
                [0, 0, 0, 255],
                "rounded corner {scale} {transform:?}"
            );
            assert_eq!(
                at(&pixels, 32., 28.),
                [255, 0, 0, 255],
                "window center {scale} {transform:?}"
            );
            assert_eq!(
                at(&pixels, 32., 10.),
                [196, 155, 255, 255],
                "focus ring {scale} {transform:?}"
            );
            assert_eq!(at(&pixels, 82., 10.), [0, 0, 0, 255]);
            server.set_keyboard_focus(Some(&b));
            let (pixels, changed) = draw(renderer, &mut image, &mut output, &server, scale, 1);
            assert!(changed);
            assert_eq!(at(&pixels, 32., 10.), [0, 0, 0, 255]);
            assert_eq!(at(&pixels, 82., 10.), [196, 155, 255, 255]);
            assert!(!draw(renderer, &mut image, &mut output, &server, scale, 1).1);
            if scale == 1.5
                && transform == Transform::Normal
                && let Some(path) = std::env::var_os("AFAR_APPEARANCE_PPM")
            {
                let mut bytes =
                    format!("P6\n{} {}\n255\n", image_size(scale), image_size(scale)).into_bytes();
                bytes.extend(
                    pixels
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .flat_map(|pixel| pixel[..3].iter().copied()),
                );
                std::fs::write(path, bytes).unwrap();
            }
        }
    }
    // Turning the mask off must expose the original opaque corner on an aged target.
    let mut image = renderer
        .create_buffer(Fourcc::Abgr8888, (128, 128).into())
        .unwrap();
    let mut output = OutputCompositor::new(OutputGeometry {
        size: (128, 128).into(),
        scale: 1.0.into(),
        transform: Transform::Normal,
    });
    draw(renderer, &mut image, &mut output, &server, 1., 0);
    server.set_appearance(Appearance::default());
    let (pixels, changed) = draw(renderer, &mut image, &mut output, &server, 1., 1);
    assert!(changed);
    let offset = ((12 - 5) * 128 + 12 - 3) * 4;
    assert_eq!(&pixels[offset..offset + 4], &[255, 0, 0, 255]);
    server.set_appearance(Appearance {
        focus_color: [0.25, 0.5, 0.125, 0.5],
        ..style
    });
    let (pixels, _) = draw(renderer, &mut image, &mut output, &server, 1., 1);
    let ring_offset = (5 * 128 + 79) * 4;
    for (actual, expected) in pixels[ring_offset..ring_offset + 4]
        .iter()
        .zip([64, 128, 32, 255])
    {
        assert!(
            actual.abs_diff(expected) <= 1,
            "premultiplied alpha exceeded one UNORM quantization step"
        );
    }
    let update = input_method::bitmap(&client, (40, 32), 0xffff0000);
    first.attach(Some(&update), 0, 0);
    first.damage_buffer(10, 10, 1, 1);
    first.commit();
    client.sync(&mut server);
    let elements = server
        .scene_render_elements(renderer, None, (3, 5).into(), 1.0.into())
        .unwrap();
    let body = elements
        .iter()
        .find(|element| {
            element.id()
                == &Id::from_wayland_resource(
                    server
                        .surface(server.window(&a).unwrap().surface_id())
                        .unwrap(),
                )
        })
        .unwrap();
    let commit = body.current_commit();
    drop(elements);
    let update = input_method::bitmap(&client, (40, 32), 0xffff0000);
    first.attach(Some(&update), 0, 0);
    first.damage_buffer(11, 10, 1, 1);
    first.commit();
    client.sync(&mut server);
    let elements = server
        .scene_render_elements(renderer, None, (3, 5).into(), 1.0.into())
        .unwrap();
    let body = elements
        .iter()
        .find(|element| {
            element.id()
                == &Id::from_wayland_resource(
                    server
                        .surface(server.window(&a).unwrap().surface_id())
                        .unwrap(),
                )
        })
        .unwrap();
    let damage = body.damage_since(1.0.into(), Some(commit));
    assert_eq!(
        damage.as_ref(),
        &[Rectangle::new((11, 10).into(), (1, 1).into())]
    );
    drop(elements);
    server.shutdown().unwrap();
    println!(
        "passed: rounded window pixels and focus rings on GLES at 1x/1.5x with all output transforms, aged-target cleanup, idle and partial damage"
    );
}
