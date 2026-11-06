use crate::composition::{OutputCompositor, OutputGeometry};
use smithay::backend::renderer::damage::Error as DamageError;

use super::*;

const RED: u32 = 0xffff0000;
const GREEN: u32 = 0xff00ff00;
const BLUE: u32 = 0xff0000ff;
const WHITE: u32 = 0xffffffff;

fn geometry(size: (i32, i32), scale: f64, transform: Transform) -> OutputGeometry {
    OutputGeometry {
        size: size.into(),
        scale: scale.into(),
        transform,
    }
}

fn image(renderer: &mut PixmanRenderer, size: (i32, i32)) -> Image<'static, 'static> {
    renderer
        .create_buffer(Fourcc::Argb8888, size.into())
        .unwrap()
}

fn compose(
    output: &mut OutputCompositor,
    renderer: &mut PixmanRenderer,
    image: &mut Image<'static, 'static>,
    age: usize,
    elements: &[ElementSnapshot],
) -> Result<Option<Vec<Rectangle<i32, Physical>>>, DamageError<PixmanError>> {
    let mut target = renderer.bind(image).unwrap();
    let result = output.render(
        renderer,
        &mut target,
        age,
        elements,
        Color32F::new(1.0, 1.0, 1.0, 1.0),
    )?;
    result.sync.wait().unwrap();
    Ok(result.damage.cloned())
}

#[test]
fn unchanged_outputs_skip_rendering_and_partial_updates_preserve_other_pixels() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let mut renderer = PixmanRenderer::new().unwrap();
    let mut target = image(&mut renderer, (4, 1));
    let mut output = OutputCompositor::new(geometry((4, 1), 1.0, Transform::Normal));
    let surface = client.create_surface();
    let first = client.buffer(4, 1, wl_shm::Format::Xrgb8888);
    let second = client.buffer(4, 1, wl_shm::Format::Xrgb8888);
    write_pixels(&first.file, 0, &[RED; 4]);
    write_pixels(&second.file, 0, &[RED, BLUE, RED, RED]);
    first.attach(&surface);
    surface.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &surface).id();
    let first = import(&server, &id, &mut renderer);
    assert_eq!(
        compose(&mut output, &mut renderer, &mut target, 0, &[first]).unwrap(),
        Some(vec![Rectangle::from_size((4, 1).into())])
    );
    let unchanged = import(&server, &id, &mut renderer);
    assert!(
        compose(&mut output, &mut renderer, &mut target, 1, &[unchanged])
            .unwrap()
            .is_none()
    );

    surface.attach(Some(&second.proxy), 0, 0);
    surface.damage_buffer(1, 0, 1, 1);
    surface.commit();
    client.sync(&mut server);
    let changed = import(&server, &id, &mut renderer);
    assert_eq!(
        compose(&mut output, &mut renderer, &mut target, 1, &[changed]).unwrap(),
        Some(vec![Rectangle::new((1, 0).into(), (1, 1).into())])
    );
    assert_eq!(
        read_pixels(&mut renderer, &mut target),
        [RED, BLUE, RED, RED]
    );
    surface.destroy();
    client.sync(&mut server);
    assert_eq!(second.releases(), 1);
    second.proxy.destroy();
    client.sync(&mut server);
    wait_for_pool_cleanup(&second.file);
}

#[test]
fn movement_restacking_unmapping_and_destruction_repaint_exposed_regions() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let mut renderer = PixmanRenderer::new().unwrap();
    let mut target = image(&mut renderer, (4, 1));
    let mut output = OutputCompositor::new(geometry((4, 1), 1.0, Transform::Normal));
    let parent = client.create_surface();
    let child = client.create_surface();
    let role = client.subsurface(&child, &parent);
    let red = client.buffer(4, 1, wl_shm::Format::Xrgb8888);
    let green = client.buffer(1, 1, wl_shm::Format::Xrgb8888);
    write_pixels(&red.file, 0, &[RED; 4]);
    write_pixels(&green.file, 0, &[GREEN]);
    red.attach(&parent);
    green.attach(&child);
    child.commit();
    parent.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &parent).id();
    let elements = tree::tree(&server, &id, &mut renderer);
    compose(&mut output, &mut renderer, &mut target, 0, &elements).unwrap();
    assert_eq!(
        read_pixels(&mut renderer, &mut target),
        [GREEN, RED, RED, RED]
    );

    role.set_position(2, 0);
    parent.commit();
    client.sync(&mut server);
    let moved = tree::tree(&server, &id, &mut renderer);
    compose(&mut output, &mut renderer, &mut target, 1, &moved).unwrap();
    assert_eq!(
        read_pixels(&mut renderer, &mut target),
        [RED, RED, GREEN, RED]
    );
    role.place_below(&parent);
    parent.commit();
    client.sync(&mut server);
    let below = tree::tree(&server, &id, &mut renderer);
    compose(&mut output, &mut renderer, &mut target, 1, &below).unwrap();
    assert_eq!(read_pixels(&mut renderer, &mut target), [RED; 4]);
    role.place_above(&parent);
    parent.commit();
    client.sync(&mut server);
    let above = tree::tree(&server, &id, &mut renderer);
    compose(&mut output, &mut renderer, &mut target, 1, &above).unwrap();
    assert_eq!(
        read_pixels(&mut renderer, &mut target),
        [RED, RED, GREEN, RED]
    );
    child.attach(None, 0, 0);
    child.commit();
    parent.commit();
    client.sync(&mut server);
    let hidden = tree::tree(&server, &id, &mut renderer);
    compose(&mut output, &mut renderer, &mut target, 1, &hidden).unwrap();
    assert_eq!(read_pixels(&mut renderer, &mut target), [RED; 4]);
    parent.destroy();
    client.sync(&mut server);
    compose(&mut output, &mut renderer, &mut target, 1, &[]).unwrap();
    assert_eq!(read_pixels(&mut renderer, &mut target), [WHITE; 4]);
}

#[test]
fn occluded_updates_skip_rendering_until_revealed_and_alpha_is_not_occlusion() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let mut renderer = PixmanRenderer::new().unwrap();
    let mut target = image(&mut renderer, (3, 1));
    let mut output = OutputCompositor::new(geometry((3, 1), 1.0, Transform::Normal));
    let parent = client.create_surface();
    let child = client.create_surface();
    let role = client.subsurface(&child, &parent);
    let red = client.buffer(2, 1, wl_shm::Format::Xrgb8888);
    let green = client.buffer(2, 1, wl_shm::Format::Xrgb8888);
    let blue = client.buffer(2, 1, wl_shm::Format::Xrgb8888);
    let transparent = client.buffer(2, 1, wl_shm::Format::Argb8888);
    write_pixels(&red.file, 0, &[RED; 2]);
    write_pixels(&green.file, 0, &[GREEN; 2]);
    write_pixels(&blue.file, 0, &[BLUE; 2]);
    write_pixels(&transparent.file, 0, &[0x80000080; 2]);
    red.attach(&parent);
    blue.attach(&child);
    child.commit();
    parent.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &parent).id();
    let original = tree::tree(&server, &id, &mut renderer);
    compose(&mut output, &mut renderer, &mut target, 0, &original).unwrap();
    green.attach(&parent);
    parent.commit();
    client.sync(&mut server);
    let occluded = tree::tree(&server, &id, &mut renderer);
    assert!(
        compose(&mut output, &mut renderer, &mut target, 1, &occluded)
            .unwrap()
            .is_none()
    );
    assert_eq!(read_pixels(&mut renderer, &mut target), [BLUE, BLUE, WHITE]);

    transparent.attach(&child);
    child.commit();
    parent.commit();
    client.sync(&mut server);
    let translucent = tree::tree(&server, &id, &mut renderer);
    compose(&mut output, &mut renderer, &mut target, 1, &translucent).unwrap();
    assert_eq!(
        read_pixels(&mut renderer, &mut target),
        [0xff007f80, 0xff007f80, WHITE]
    );
    role.set_position(1, 0);
    parent.commit();
    client.sync(&mut server);
    let moved = tree::tree(&server, &id, &mut renderer);
    compose(&mut output, &mut renderer, &mut target, 1, &moved).unwrap();
    assert_eq!(
        read_pixels(&mut renderer, &mut target),
        [GREEN, 0xff007f80, 0xff7f7fff]
    );
}

#[test]
fn alternating_buffers_replay_damage_and_invalidated_history_forces_a_full_repaint() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let mut renderer = PixmanRenderer::new().unwrap();
    let mut first_target = image(&mut renderer, (2, 1));
    let mut second_target = image(&mut renderer, (2, 1));
    let mut output = OutputCompositor::new(geometry((2, 1), 1.0, Transform::Normal));
    let surface = client.create_surface();
    let red = client.buffer(2, 1, wl_shm::Format::Xrgb8888);
    let blue = client.buffer(2, 1, wl_shm::Format::Xrgb8888);
    let green = client.buffer(2, 1, wl_shm::Format::Xrgb8888);
    write_pixels(&red.file, 0, &[RED; 2]);
    write_pixels(&blue.file, 0, &[BLUE, RED]);
    write_pixels(&green.file, 0, &[BLUE, GREEN]);
    red.attach(&surface);
    surface.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &surface).id();
    let initial = import(&server, &id, &mut renderer);
    compose(&mut output, &mut renderer, &mut first_target, 0, &[initial]).unwrap();
    let initial = import(&server, &id, &mut renderer);
    compose(
        &mut output,
        &mut renderer,
        &mut second_target,
        0,
        &[initial],
    )
    .unwrap();

    for (buffer, x, target) in [
        (&blue, 0, &mut first_target),
        (&green, 1, &mut second_target),
    ] {
        surface.attach(Some(&buffer.proxy), 0, 0);
        surface.damage_buffer(x, 0, 1, 1);
        surface.commit();
        client.sync(&mut server);
        let element = import(&server, &id, &mut renderer);
        compose(&mut output, &mut renderer, target, 2, &[element]).unwrap();
    }
    assert_eq!(read_pixels(&mut renderer, &mut first_target), [BLUE, RED]);
    assert_eq!(
        read_pixels(&mut renderer, &mut second_target),
        [BLUE, GREEN]
    );
    let mut unknown_target = image(&mut renderer, (2, 1));
    let element = import(&server, &id, &mut renderer);
    assert_eq!(
        compose(
            &mut output,
            &mut renderer,
            &mut unknown_target,
            0,
            &[element]
        )
        .unwrap(),
        Some(vec![Rectangle::from_size((2, 1).into())])
    );
    assert_eq!(
        read_pixels(&mut renderer, &mut unknown_target),
        [BLUE, GREEN]
    );
    output.invalidate();
    let element = import(&server, &id, &mut renderer);
    assert_eq!(
        compose(&mut output, &mut renderer, &mut first_target, 1, &[element]).unwrap(),
        Some(vec![Rectangle::from_size((2, 1).into())])
    );
    assert_eq!(read_pixels(&mut renderer, &mut first_target), [BLUE, GREEN]);
}

#[test]
fn output_geometry_changes_force_a_full_repaint_but_identical_configuration_does_not() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let mut renderer = PixmanRenderer::new().unwrap();
    let mut output = OutputCompositor::new(geometry((2, 1), 1.0, Transform::Normal));
    let mut target = image(&mut renderer, (2, 1));
    let surface = client.create_surface();
    let buffer = client.buffer(2, 1, wl_shm::Format::Xrgb8888);
    write_pixels(&buffer.file, 0, &[RED, BLUE]);
    buffer.attach(&surface);
    surface.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &surface).id();
    let element = import(&server, &id, &mut renderer);
    compose(&mut output, &mut renderer, &mut target, 0, &[element]).unwrap();
    output.configure(geometry((2, 1), 1.0, Transform::Normal));
    let element = import(&server, &id, &mut renderer);
    assert!(
        compose(&mut output, &mut renderer, &mut target, 1, &[element])
            .unwrap()
            .is_none()
    );

    for (transform, expected) in [
        (
            Transform::Normal,
            [
                RED, 0xffbf003f, 0xff3f00bf, BLUE, RED, 0xffbf003f, 0xff3f00bf, BLUE,
            ],
        ),
        (
            Transform::_180,
            [
                BLUE, 0xff3f00bf, 0xffbf003f, RED, BLUE, 0xff3f00bf, 0xffbf003f, RED,
            ],
        ),
    ] {
        output.configure(geometry((4, 2), 2.0, transform));
        let mut target = image(&mut renderer, (4, 2));
        let element = import(&server, &id, &mut renderer);
        assert_eq!(
            compose(&mut output, &mut renderer, &mut target, 1, &[element]).unwrap(),
            Some(vec![Rectangle::from_size((4, 2).into())])
        );
        assert_eq!(read_pixels(&mut renderer, &mut target), expected);
    }
}

#[test]
fn failed_rendering_does_not_leave_history_that_skips_the_recovery_frame() {
    let mut server = WaylandServer::new().unwrap();
    let mut invalid = TestClient::connect(&mut server);
    let mut healthy = TestClient::connect(&mut server);
    let mut renderer = PixmanRenderer::new().unwrap();
    let mut output = OutputCompositor::new(geometry((2, 1), 1.0, Transform::Normal));
    let mut target = image(&mut renderer, (2, 1));
    let bad_surface = invalid.create_surface();
    let good_surface = healthy.create_surface();
    let bad_buffer = invalid.buffer(2, 1, wl_shm::Format::Xrgb8888);
    let good_buffer = healthy.buffer(1, 1, wl_shm::Format::Xrgb8888);
    write_pixels(&good_buffer.file, 0, &[GREEN]);
    bad_buffer.attach(&bad_surface);
    good_buffer.attach(&good_surface);
    bad_surface.commit();
    good_surface.commit();
    invalid.sync(&mut server);
    healthy.sync(&mut server);
    let bad_id = invalid.server_surface(&server, &bad_surface).id();
    let good_id = healthy.server_surface(&server, &good_surface).id();
    let bad = import(&server, &bad_id, &mut renderer);
    bad_buffer.file.set_len(0).unwrap();
    let failure = compose(&mut output, &mut renderer, &mut target, 0, &[bad]).unwrap_err();
    match failure {
        DamageError::RenderingAborted {
            error: PixmanError::BufferAccessError(BufferAccessError::BadMap),
            sync,
        } => sync.wait().unwrap(),
        error => panic!("unexpected render error: {error}"),
    }
    server.flush().unwrap();
    let good = import(&server, &good_id, &mut renderer);
    assert_eq!(
        compose(&mut output, &mut renderer, &mut target, 1, &[good]).unwrap(),
        Some(vec![Rectangle::from_size((2, 1).into())])
    );
    assert_eq!(read_pixels(&mut renderer, &mut target), [GREEN, WHITE]);
    wait_for_pool_cleanup(&bad_buffer.file);
}
