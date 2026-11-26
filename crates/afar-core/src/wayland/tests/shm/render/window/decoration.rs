use super::*;
use wayland_protocols::xdg::decoration::zv1::client::{
    zxdg_decoration_manager_v1::ZxdgDecorationManagerV1,
    zxdg_toplevel_decoration_v1::{self, Mode},
};

delegate_noop!(Probe: ZxdgDecorationManagerV1);

impl Dispatch<zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1, Arc<Mutex<Vec<Mode>>>>
    for Probe
{
    fn event(
        _: &mut Self,
        _: &zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1,
        event: zxdg_toplevel_decoration_v1::Event,
        modes: &Arc<Mutex<Vec<Mode>>>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zxdg_toplevel_decoration_v1::Event::Configure { mode } = event {
            modes.lock().unwrap().push(mode.into_result().unwrap());
        }
    }
}

#[test]
fn decoration_negotiation_retains_the_desktop_mode_through_remapping() {
    let mut server = WaylandServer::new().unwrap();
    server.set_client_window_decorations(true);
    let mut client = TestClient::connect(&mut server);
    let native = Native::new(&client);
    let modes = Arc::new(Mutex::new(Vec::new()));
    let decoration = client
        .probe
        .decorations
        .as_ref()
        .unwrap()
        .get_toplevel_decoration(&native.top, &client.queue.handle(), modes.clone());
    decoration.set_mode(Mode::ServerSide);
    let serial = native.initial(&mut client, &mut server);
    assert_eq!(*modes.lock().unwrap(), [Mode::ClientSide]);
    native.xdg.ack_configure(serial);
    let buffer = client.buffer(3, 1, wl_shm::Format::Argb8888);
    buffer.attach(&native.surface);
    native.surface.commit();
    client.sync(&mut server);
    let id = native.id(&server, &client);
    server.place_window(&id, (0, 0).into());
    server.set_client_window_decorations(false);
    client.sync(&mut server);
    assert_eq!(*modes.lock().unwrap(), [Mode::ClientSide, Mode::ServerSide]);
    decoration.set_mode(Mode::ClientSide);
    decoration.unset_mode();
    client.sync(&mut server);
    assert_eq!(*modes.lock().unwrap(), [Mode::ClientSide, Mode::ServerSide]);
    native.surface.attach(None, 0, 0);
    native.surface.commit();
    client.sync(&mut server);
    server.set_client_window_decorations(true);
    native.map(&mut client, &mut server, &buffer);
    assert!(server.window(&id).unwrap().is_mapped());
    assert_eq!(modes.lock().unwrap().last(), Some(&Mode::ClientSide));
    decoration.destroy();
    client.sync(&mut server);
    native.destroy();
    client.sync(&mut server);
    assert!(server.window(&id).is_none());
}
