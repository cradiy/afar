use std::os::unix::fs::FileExt;

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            Bind, Color32F, ExportMem, Frame, Offscreen, Renderer, TextureFilter,
            element::{Element, RenderElement, surface::WaylandSurfaceRenderElement},
            pixman::{PixmanError, PixmanRenderer},
        },
    },
    reexports::pixman::Image,
    utils::{Physical, Rectangle, Size},
    wayland::shm::BufferAccessError,
};
use wayland_client::protocol::wl_output::Transform as ClientTransform;

use super::*;

mod cache;
mod commit_timing;
mod completion;
mod frame;
mod output;
mod shutdown;
mod single_pixel;
mod source;
mod tree;
mod updates;
mod window;

type ElementSnapshot = WaylandSurfaceRenderElement<PixmanRenderer>;

fn write_pixels(file: &File, offset: u64, pixels: &[u32]) {
    let bytes: Vec<_> = pixels
        .iter()
        .flat_map(|pixel| pixel.to_ne_bytes())
        .collect();
    file.write_all_at(&bytes, offset).unwrap();
}

fn import(server: &WaylandServer, id: &ObjectId, renderer: &mut PixmanRenderer) -> ElementSnapshot {
    server
        .surface_render_element(id, renderer, (0.0, 0.0).into())
        .unwrap()
        .unwrap()
}

fn draw(
    renderer: &mut PixmanRenderer,
    target: &mut Image<'static, 'static>,
    element: &ElementSnapshot,
    damage: &[Rectangle<i32, Physical>],
) -> Result<(), PixmanError> {
    let size = Size::from((target.width() as i32, target.height() as i32));
    let mut target = renderer.bind(target)?;
    let mut frame = renderer.render(&mut target, size, Transform::Normal)?;
    frame.clear(Color32F::new(1.0, 1.0, 1.0, 1.0), damage)?;
    element.draw(
        &mut frame,
        element.src(),
        element.geometry(1.0.into()),
        damage,
        &element.opaque_regions(1.0.into()),
        None,
    )?;
    frame.finish()?.wait().unwrap();
    Ok(())
}

fn read_pixels(renderer: &mut PixmanRenderer, target: &mut Image<'static, 'static>) -> Vec<u32> {
    let size = Size::from((target.width() as i32, target.height() as i32));
    let target = renderer.bind(target).unwrap();
    let mapping = renderer
        .copy_framebuffer(&target, Rectangle::from_size(size), Fourcc::Argb8888)
        .unwrap();
    renderer
        .map_texture(&mapping)
        .unwrap()
        .as_chunks::<4>()
        .0
        .iter()
        .copied()
        .map(u32::from_ne_bytes)
        .collect()
}

fn render_pixels(renderer: &mut PixmanRenderer, element: &ElementSnapshot) -> Vec<u32> {
    let size = element.geometry(1.0.into()).size;
    let mut target = renderer
        .create_buffer(Fourcc::Argb8888, (size.w, size.h).into())
        .unwrap();
    draw(
        renderer,
        &mut target,
        element,
        &[Rectangle::from_size(size)],
    )
    .unwrap();
    read_pixels(renderer, &mut target)
}

#[test]
fn required_formats_render_pixels_with_pool_offset_stride_and_alpha() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let mut renderer = PixmanRenderer::new().unwrap();
    let surface = client.create_surface();
    client.sync(&mut server);
    let id = client.server_surface(&server, &surface).id();

    for (format, pixels, expected) in [
        (
            wl_shm::Format::Argb8888,
            [0xffff0000, 0x80008000, 0xff0000ff, 0x00000000],
            [0xffff0000, 0xff7fff7f, 0xff0000ff, 0xffffffff],
        ),
        (
            wl_shm::Format::Xrgb8888,
            [0x00ff0000, 0x0000ff00, 0x000000ff, 0x00000000],
            [0xffff0000, 0xff00ff00, 0xff0000ff, 0xff000000],
        ),
    ] {
        let (file, pool) = client.pool(64);
        write_pixels(&file, 0, &[0xffaa55aa; 16]);
        write_pixels(&file, 8, &pixels[..2]);
        write_pixels(&file, 20, &pixels[2..]);
        let buffer = pool.create_buffer(
            8,
            2,
            2,
            12,
            format,
            &client.queue.handle(),
            Arc::new(AtomicUsize::new(0)),
        );
        pool.destroy();
        surface.attach(Some(&buffer), 0, 0);
        // A first import must initialize the whole texture even with partial damage.
        surface.damage_buffer(0, 0, 1, 1);
        surface.commit();
        client.sync(&mut server);
        let element = import(&server, &id, &mut renderer);
        assert_eq!(render_pixels(&mut renderer, &element), expected);
        surface.attach(None, 0, 0);
        surface.commit();
        buffer.destroy();
        client.sync(&mut server);
        drop(element);
        wait_for_pool_cleanup(&file);
    }
}

#[test]
fn geometry_only_commits_change_rendered_pixels_without_replacing_content() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let mut renderer = PixmanRenderer::new().unwrap();
    renderer.downscale_filter(TextureFilter::Nearest).unwrap();
    let surface = client.create_surface();
    let buffer = client.buffer(4, 2, wl_shm::Format::Xrgb8888);
    write_pixels(
        &buffer.file,
        0,
        &[
            0xffff0000, 0xffff0000, 0xff0000ff, 0xff0000ff, 0xffff0000, 0xffff0000, 0xff0000ff,
            0xff0000ff,
        ],
    );
    buffer.attach(&surface);
    surface.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &surface).id();
    let original = import(&server, &id, &mut renderer);

    surface.set_buffer_scale(2);
    surface.set_buffer_transform(ClientTransform::_180);
    surface.commit();
    client.sync(&mut server);
    let changed = import(&server, &id, &mut renderer);
    assert_eq!(
        render_pixels(&mut renderer, &changed),
        [0xff0000ff, 0xffff0000]
    );
    assert_eq!(
        render_pixels(&mut renderer, &original),
        [
            0xffff0000, 0xffff0000, 0xff0000ff, 0xff0000ff, 0xffff0000, 0xffff0000, 0xff0000ff,
            0xff0000ff,
        ]
    );
}

#[test]
fn replacement_updates_damaged_pixels_and_holds_old_content_until_consumed() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let mut renderer = PixmanRenderer::new().unwrap();
    let surface = client.create_surface();
    let first = client.buffer(2, 2, wl_shm::Format::Argb8888);
    let second = client.buffer(2, 2, wl_shm::Format::Argb8888);
    write_pixels(&first.file, 0, &[0xffff0000; 4]);
    write_pixels(
        &second.file,
        0,
        &[0xffff0000, 0xff0000ff, 0xffff0000, 0xffff0000],
    );
    first.attach(&surface);
    surface.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &surface).id();
    let previous = import(&server, &id, &mut renderer);
    let mut target = renderer
        .create_buffer(Fourcc::Argb8888, (2, 2).into())
        .unwrap();
    draw(
        &mut renderer,
        &mut target,
        &previous,
        &[Rectangle::from_size((2, 1).into())],
    )
    .unwrap();

    surface.attach(Some(&second.proxy), 0, 0);
    surface.damage_buffer(1, 0, 1, 1);
    surface.commit();
    client.sync(&mut server);
    let current = import(&server, &id, &mut renderer);
    let damage = current.damage_since(1.0.into(), Some(previous.current_commit()));
    draw(&mut renderer, &mut target, &current, &damage).unwrap();
    assert_eq!(
        read_pixels(&mut renderer, &mut target),
        [0xffff0000, 0xff0000ff, 0x00000000, 0x00000000]
    );
    assert_eq!(render_pixels(&mut renderer, &previous), [0xffff0000; 4]);
    assert_eq!(first.releases(), 0);
    drop(previous);
    client.sync(&mut server);
    assert_eq!(first.releases(), 1);

    surface.attach(None, 0, 0);
    surface.commit();
    client.sync(&mut server);
    assert!(
        server
            .surface_render_element(&id, &mut renderer, (0.0, 0.0).into())
            .unwrap()
            .is_none()
    );
    assert_eq!(second.releases(), 0);
    drop(current);
    client.sync(&mut server);
    assert_eq!(second.releases(), 1);
}

#[test]
fn imported_pixels_survive_protocol_destruction_and_disconnect_then_release_the_pool() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let mut renderer = PixmanRenderer::new().unwrap();
    let surface = client.create_surface();
    let buffer = client.buffer(2, 2, wl_shm::Format::Argb8888);
    write_pixels(&buffer.file, 0, &[0xff123456; 4]);
    buffer.attach(&surface);
    surface.commit();
    client.sync(&mut server);
    let id = client.server_surface(&server, &surface).id();
    let element = import(&server, &id, &mut renderer);

    buffer.proxy.destroy();
    surface.destroy();
    client.sync(&mut server);
    client.disconnect(&mut server);
    assert_eq!(render_pixels(&mut renderer, &element), [0xff123456; 4]);
    drop(element);
    wait_for_pool_cleanup(&buffer.file);
}

#[test]
fn truncated_client_memory_returns_an_error_without_breaking_other_clients() {
    let mut server = WaylandServer::new().unwrap();
    let mut bad_client = TestClient::connect(&mut server);
    let mut good_client = TestClient::connect(&mut server);
    let mut renderer = PixmanRenderer::new().unwrap();
    let bad_surface = bad_client.create_surface();
    let good_surface = good_client.create_surface();
    let bad_buffer = bad_client.buffer(2, 2, wl_shm::Format::Argb8888);
    let good_buffer = good_client.buffer(2, 2, wl_shm::Format::Argb8888);
    write_pixels(&good_buffer.file, 0, &[0xffabcdef; 4]);
    bad_buffer.attach(&bad_surface);
    good_buffer.attach(&good_surface);
    bad_surface.commit();
    good_surface.commit();
    bad_client.sync(&mut server);
    good_client.sync(&mut server);
    let bad_id = bad_client.server_surface(&server, &bad_surface).id();
    let good_id = good_client.server_surface(&server, &good_surface).id();
    let bad_element = import(&server, &bad_id, &mut renderer);
    bad_buffer.file.set_len(0).unwrap();
    let mut target = renderer
        .create_buffer(Fourcc::Argb8888, (2, 2).into())
        .unwrap();
    assert!(matches!(
        draw(
            &mut renderer,
            &mut target,
            &bad_element,
            &[Rectangle::from_size((2, 2).into())]
        ),
        Err(PixmanError::BufferAccessError(BufferAccessError::BadMap))
    ));
    drop(bad_element);
    server.flush().unwrap();
    assert!(server.surface(&bad_id).is_none());
    assert!(bad_client.data.upgrade().is_none());
    bad_client.assert_server_socket_closed();
    let good_element = import(&server, &good_id, &mut renderer);
    assert_eq!(render_pixels(&mut renderer, &good_element), [0xffabcdef; 4]);
    good_client.sync(&mut server);
    wait_for_pool_cleanup(&bad_buffer.file);
}
