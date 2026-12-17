use std::sync::{Arc, Mutex};

use wayland_client::protocol::wl_registry;
use wayland_protocols::wp::color_representation::v1::client::{
    wp_color_representation_manager_v1::{self as manager, WpColorRepresentationManagerV1},
    wp_color_representation_surface_v1::{
        AlphaMode, ChromaLocation, Coefficients, Error as SurfaceError, Range,
        WpColorRepresentationSurfaceV1,
    },
};

use super::*;
use crate::wayland::color_representation::surface_color_representation;

#[derive(Default)]
struct ColorRepEvents {
    manager: Option<WpColorRepresentationManagerV1>,
    alpha_modes: Vec<AlphaMode>,
    coeffs_and_ranges: Vec<(Coefficients, Range)>,
    done: usize,
}

type SharedColorRep = Arc<Mutex<ColorRepEvents>>;

delegate_noop!(Probe: WpColorRepresentationSurfaceV1);

impl Dispatch<wl_registry::WlRegistry, SharedColorRep> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        data: &SharedColorRep,
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "wp_color_representation_manager_v1"
        {
            assert_eq!(version, 1);
            let mgr = registry.bind(name, 1, queue, data.clone());
            data.lock().unwrap().manager = Some(mgr);
        }
    }
}

impl Dispatch<WpColorRepresentationManagerV1, SharedColorRep> for Probe {
    fn event(
        _: &mut Self,
        _: &WpColorRepresentationManagerV1,
        event: manager::Event,
        data: &SharedColorRep,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut events = data.lock().unwrap();
        match event {
            manager::Event::SupportedAlphaMode { alpha_mode } => {
                events.alpha_modes.push(alpha_mode.into_result().unwrap());
            }
            manager::Event::SupportedCoefficientsAndRanges {
                coefficients,
                range,
            } => {
                events.coeffs_and_ranges.push((
                    coefficients.into_result().unwrap(),
                    range.into_result().unwrap(),
                ));
            }
            manager::Event::Done => {
                events.done += 1;
            }
            _ => {}
        }
    }
}

fn create_surface(client: &TestClient) -> wayland_client::protocol::wl_surface::WlSurface {
    client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&client.queue.handle(), ())
}

fn bind_color_rep(client: &mut TestClient, server: &mut WaylandServer) -> SharedColorRep {
    let shared = SharedColorRep::default();
    let _registry = client
        .connection
        .display()
        .get_registry(&client.queue.handle(), shared.clone());
    client.sync(server);
    client.sync(server);
    shared
}

fn expect_protocol_error(
    client: &mut TestClient,
    server: &mut WaylandServer,
    expected_interface: &str,
    expected_code: u32,
) {
    client.connection.flush().unwrap();
    server.dispatch().unwrap();
    let read = client.queue.prepare_read().unwrap();
    let fd = read.connection_fd();
    assert_eq!(
        poll(
            &mut [PollFd::new(&fd, PollFlags::IN)],
            Some(&Timespec::try_from(Duration::from_secs(2)).unwrap())
        )
        .unwrap(),
        1
    );
    assert!(read.read().is_err());
    let err = client
        .connection
        .protocol_error()
        .expect("expected protocol error");
    assert_eq!(err.object_interface, expected_interface);
    assert_eq!(err.code, expected_code);
}

#[test]
fn color_representation_advertises_supported_subset_and_double_buffers_surface_state() {
    let mut server = WaylandServer::new().unwrap();
    mode::output(&mut server, (64, 64), 1., (0, 0));

    let mut client = TestClient::connect(&mut server);
    let shared = bind_color_rep(&mut client, &mut server);
    let mgr = {
        let events = shared.lock().unwrap();
        assert_eq!(events.alpha_modes, [AlphaMode::PremultipliedElectrical]);
        assert_eq!(
            events.coeffs_and_ranges,
            [(Coefficients::Identity, Range::Full)]
        );
        assert_eq!(events.done, 1);
        events.manager.clone().unwrap()
    };

    let buf = client.buffer(16, 16, wl_shm::Format::Argb8888);
    let surface = create_surface(&client);
    let cr = mgr.get_surface(&surface, &client.queue.handle(), ());
    cr.set_alpha_mode(AlphaMode::PremultipliedElectrical);
    cr.set_coefficients_and_range(Coefficients::Identity, Range::Full);
    client.sync(&mut server);

    let srv_surface = server.state.surfaces.values().next().unwrap().clone();
    // Double-buffered: state is NOT committed until wl_surface.commit.
    assert_eq!(surface_color_representation(&srv_surface).alpha_mode, None);
    assert_eq!(
        surface_color_representation(&srv_surface).coefficients_and_range,
        None
    );

    surface.attach(Some(&buf.proxy), 0, 0);
    surface.commit();
    client.sync(&mut server);
    let committed = surface_color_representation(&srv_surface);
    assert_eq!(
        committed.alpha_mode,
        Some(smithay::reexports::wayland_protocols::wp::color_representation::v1::server::wp_color_representation_surface_v1::AlphaMode::PremultipliedElectrical)
    );
    assert_eq!(
        committed.coefficients_and_range,
        Some((
            smithay::reexports::wayland_protocols::wp::color_representation::v1::server::wp_color_representation_surface_v1::Coefficients::Identity,
            smithay::reexports::wayland_protocols::wp::color_representation::v1::server::wp_color_representation_surface_v1::Range::Full,
        ))
    );

    // Destroying the surface extension unsets metadata on the next commit and allows rebinding.
    cr.destroy();
    client.sync(&mut server);
    assert!(surface_color_representation(&srv_surface).alpha_mode.is_some());

    surface.commit();
    client.sync(&mut server);
    assert_eq!(surface_color_representation(&srv_surface).alpha_mode, None);
    assert_eq!(
        surface_color_representation(&srv_surface).coefficients_and_range,
        None
    );

    // Rebinding after destroy succeeds cleanly.
    let rebound = mgr.get_surface(&surface, &client.queue.handle(), ());
    rebound.set_alpha_mode(AlphaMode::PremultipliedElectrical);
    surface.commit();
    client.sync(&mut server);
    assert!(surface_color_representation(&srv_surface).alpha_mode.is_some());
}

#[test]
fn color_representation_enforces_protocol_errors_without_affecting_other_clients() {
    let mut server = WaylandServer::new().unwrap();
    mode::output(&mut server, (64, 64), 1., (0, 0));

    let mut healthy = TestClient::connect(&mut server);
    let healthy_reg = bind_color_rep(&mut healthy, &mut server);
    let healthy_mgr = healthy_reg.lock().unwrap().manager.clone().unwrap();
    let healthy_surface = create_surface(&healthy);
    let healthy_cr = healthy_mgr.get_surface(&healthy_surface, &healthy.queue.handle(), ());
    healthy_cr.set_alpha_mode(AlphaMode::PremultipliedElectrical);
    healthy_surface.commit();
    healthy.sync(&mut server);

    // 1. surface_exists error on duplicate get_surface
    {
        let mut bad = TestClient::connect(&mut server);
        let mgr = bind_color_rep(&mut bad, &mut server)
            .lock()
            .unwrap()
            .manager
            .clone()
            .unwrap();
        let surf = create_surface(&bad);
        let _first = mgr.get_surface(&surf, &bad.queue.handle(), ());
        let _second = mgr.get_surface(&surf, &bad.queue.handle(), ());
        expect_protocol_error(
            &mut bad,
            &mut server,
            "wp_color_representation_manager_v1",
            manager::Error::SurfaceExists as u32,
        );
    }

    // 2. inert error after wl_surface.destroy()
    {
        let mut bad = TestClient::connect(&mut server);
        let mgr = bind_color_rep(&mut bad, &mut server)
            .lock()
            .unwrap()
            .manager
            .clone()
            .unwrap();
        let surf = create_surface(&bad);
        let cr = mgr.get_surface(&surf, &bad.queue.handle(), ());
        surf.destroy();
        cr.set_alpha_mode(AlphaMode::PremultipliedElectrical);
        expect_protocol_error(
            &mut bad,
            &mut server,
            "wp_color_representation_surface_v1",
            SurfaceError::Inert as u32,
        );
    }

    // 3. alpha_mode error on unadvertised Straight alpha
    {
        let mut bad = TestClient::connect(&mut server);
        let mgr = bind_color_rep(&mut bad, &mut server)
            .lock()
            .unwrap()
            .manager
            .clone()
            .unwrap();
        let surf = create_surface(&bad);
        let cr = mgr.get_surface(&surf, &bad.queue.handle(), ());
        cr.set_alpha_mode(AlphaMode::Straight);
        expect_protocol_error(
            &mut bad,
            &mut server,
            "wp_color_representation_surface_v1",
            SurfaceError::AlphaMode as u32,
        );
    }

    // 4. coefficients error on unadvertised BT.709/Limited
    {
        let mut bad = TestClient::connect(&mut server);
        let mgr = bind_color_rep(&mut bad, &mut server)
            .lock()
            .unwrap()
            .manager
            .clone()
            .unwrap();
        let surf = create_surface(&bad);
        let cr = mgr.get_surface(&surf, &bad.queue.handle(), ());
        cr.set_coefficients_and_range(Coefficients::Bt709, Range::Limited);
        expect_protocol_error(
            &mut bad,
            &mut server,
            "wp_color_representation_surface_v1",
            SurfaceError::Coefficients as u32,
        );
    }

    // 5. pixel_format error when committing 4:2:0 chroma_location on RGB buffer
    //    (bufferless commit succeeds first; attaching RGB buffer triggers pixel_format error).
    {
        let mut bad = TestClient::connect(&mut server);
        let mgr = bind_color_rep(&mut bad, &mut server)
            .lock()
            .unwrap()
            .manager
            .clone()
            .unwrap();
        let surf = create_surface(&bad);
        let cr = mgr.get_surface(&surf, &bad.queue.handle(), ());
        cr.set_chroma_location(ChromaLocation::Type0);
        surf.commit();
        bad.sync(&mut server);
        assert!(bad.connection.protocol_error().is_none());

        let rgb = bad.buffer(8, 8, wl_shm::Format::Argb8888);
        surf.attach(Some(&rgb.proxy), 0, 0);
        surf.commit();
        expect_protocol_error(
            &mut bad,
            &mut server,
            "wp_color_representation_surface_v1",
            SurfaceError::PixelFormat as u32,
        );
    }

    // Healthy client remains intact.
    healthy.sync(&mut server);
    assert!(healthy.connection.protocol_error().is_none());
}
