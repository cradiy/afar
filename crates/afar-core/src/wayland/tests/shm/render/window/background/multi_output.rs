use super::*;

fn stripes(image: &TestBuffer, color: u32, phase: usize) {
    let pixels: Vec<_> = (0..96 * 64)
        .map(|index| {
            if (index % 96 + phase) % 8 < 4 {
                color
            } else {
                0xff000000
            }
        })
        .collect();
    write_pixels(&image.file, 0, &pixels);
}

#[test]
#[ignore = "requires AFAR_BLUR_RENDER_NODE; two offscreen GLES outputs without a host window"]
fn per_output_blur_uses_target_bounds_and_keeps_static_surfaces_during_background_damage() {
    let mut left_canvas = Canvas::new((96, 64), 1., Transform::Normal);
    let mut right_canvas = Canvas::new((144, 96), 1.5, Transform::Normal);
    let mut server = WaylandServer::new().unwrap();
    assert!(
        server
            .enable_background_blur(left_canvas.device.renderer())
            .unwrap()
    );
    let first_config = OutputConfiguration {
        transform: smithay::utils::Transform::Normal,
        size: (96, 64).into(),
        location: (-96, 5).into(),
        scale: 1.,
        refresh_millihertz: 60_000,
    };
    server.publish_output(OutputDescription::nested(), first_config);
    let mut first = server.output_identity().unwrap();
    let second_config = OutputConfiguration {
        transform: smithay::utils::Transform::Normal,
        size: (144, 96).into(),
        location: (24, -10).into(),
        scale: 1.5,
        refresh_millihertz: 144_000,
    };
    let second = super::super::output::additional(&mut server, "DP-1", second_config);
    let mut client = TestClient::connect(&mut server);
    let globals = bind(&mut client, &mut server);
    let glass = client.buffer(64, 40, wl_shm::Format::Argb8888);
    write_pixels(&glass.file, 0, &[0x40000000; 64 * 40]);
    let mut backgrounds = Vec::new();
    let mut foregrounds = Vec::new();
    for (output, configuration, color) in [
        (&first, first_config, 0xffff0000),
        (&second, second_config, 0xff0000ff),
    ] {
        server.state.outputs.focus(output);
        let background = Native::new(&client);
        let image = client.buffer(96, 64, wl_shm::Format::Xrgb8888);
        stripes(&image, color, 0);
        background.map(&mut client, &mut server, &image);
        server.place_window(&background.id(&server, &client), configuration.location);
        let foreground = Native::new(&client);
        foreground.map(&mut client, &mut server, &glass);
        server.place_window(
            &foreground.id(&server, &client),
            configuration.location + Point::from((16, 8)),
        );
        let hint = effect(&client, &globals, &foreground.surface);
        let region = client
            .probe
            .compositor
            .as_ref()
            .unwrap()
            .create_region(&client.queue.handle(), ());
        region.add(0, 0, 64, 40);
        hint.set_blur_region(Some(&region));
        region.destroy();
        foreground.surface.commit();
        client.sync(&mut server);
        backgrounds.push((background, image, color));
        foregrounds.push((foreground, hint));
    }
    for phase in 0..8 {
        if phase == 3 {
            server.state.outputs.focus(&second);
            assert!(server.replace_output(&first, OutputDescription::nested(), first_config));
            first = server
                .outputs()
                .find(|(output, _)| output.name() == "afar-nested-0")
                .unwrap()
                .0
                .downgrade();
            assert_eq!(server.output_identity(), Some(second.clone()));
        }
        for (background, image, color) in &backgrounds {
            stripes(image, *color, phase);
            background.surface.damage_buffer(0, 0, 96, 64);
            background.surface.commit();
        }
        client.sync(&mut server);
        server.state.outputs.focus(&second);
        let (left, _) = left_canvas.draw_on(&server, Some(&first), first_config.location);
        server.state.outputs.focus(&first);
        let (right, _) = right_canvas.draw_on(&server, Some(&second), second_config.location);
        for x in 40..48 {
            let pixel = left[16 * 96 + x];
            assert!(
                (20..180).contains(&((pixel >> 16) & 255)),
                "left blur disappeared: {pixel:#x}"
            );
            assert_eq!(pixel & 255, 0);
        }
        for x in 60..72 {
            let pixel = right[24 * 144 + x];
            assert!(
                (20..180).contains(&(pixel & 255)),
                "right blur disappeared: {pixel:#x}"
            );
            assert_eq!((pixel >> 16) & 255, 0);
        }
        assert!(
            !left_canvas
                .draw_on(&server, Some(&first), first_config.location)
                .1
        );
        assert!(
            !right_canvas
                .draw_on(&server, Some(&second), second_config.location)
                .1
        );
    }
}
