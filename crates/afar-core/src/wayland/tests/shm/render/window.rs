use smithay::{backend::renderer::pixman::PixmanRenderer, utils::Rectangle};
use wayland_protocols::xdg::shell::client::{xdg_popup, xdg_positioner, xdg_surface, xdg_toplevel};

use super::*;

mod activation;
mod agent_space;
mod alpha_modifier;
mod always_on_top;
mod app_menu;
mod appearance;
mod background;
mod bell;
mod bounds;
mod capture;
mod color_management;
mod color_representation;
mod content_type;
mod data_device;
mod decoration;
mod dialog;
mod dmabuf_scanout;
mod drm_lease;
mod export_dmabuf;
mod fifo;
mod focus_grab;
mod foreign_toplevel;
mod global_shortcuts;
mod idle_inhibit;
mod input_activity;
mod input_coordinates;
mod input_method;
mod input_timestamps;
mod installed_client;
mod interaction;
mod keyboard;
mod layer;
mod layout;
mod minimize;
mod mode;
mod motion;
mod output;
mod owner_resize;
mod placement;
mod pointer;
mod popup;
mod presentation;
mod scaling;
mod scene;
mod screencopy;
mod screenshot;
mod security_context;
mod session_lock;
mod shortcut_inhibit;
mod space;
mod suspension;
mod tablet;
mod tearing;
mod text_v1;
mod toplevel_icon;
mod toplevel_management;
mod toplevel_tag;
mod touch;
mod transient_seat;
mod transitions;
mod xdg_foreign;

#[derive(Default)]
struct Events {
    serials: Vec<u32>,
    sizes: Vec<(i32, i32)>,
    states: Vec<Vec<u8>>,
    capabilities: Vec<Vec<u8>>,
    bounds: Vec<(usize, i32, i32)>,
    closes: usize,
    dismissed: usize,
}

type SharedEvents = Arc<Mutex<Events>>;

struct Native {
    surface: wl_surface::WlSurface,
    xdg: xdg_surface::XdgSurface,
    top: xdg_toplevel::XdgToplevel,
    events: SharedEvents,
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for Probe {
    fn event(
        _: &mut Self,
        base: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            base.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, SharedEvents> for Probe {
    fn event(
        _: &mut Self,
        _: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        events: &SharedEvents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            events.lock().unwrap().serials.push(serial);
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, SharedEvents> for Probe {
    fn event(
        _: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        events: &SharedEvents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut events = events.lock().unwrap();
        match event {
            xdg_toplevel::Event::Configure {
                width,
                height,
                states,
            } => {
                events.sizes.push((width, height));
                events.states.push(states);
            }
            xdg_toplevel::Event::WmCapabilities { capabilities } => {
                events.capabilities.push(capabilities)
            }
            xdg_toplevel::Event::Close => events.closes += 1,
            xdg_toplevel::Event::ConfigureBounds { width, height } => {
                let count = events.sizes.len();
                events.bounds.push((count, width, height));
            }
            _ => panic!("unexpected toplevel event"),
        }
    }
}

impl Dispatch<xdg_popup::XdgPopup, SharedEvents> for Probe {
    fn event(
        _: &mut Self,
        _: &xdg_popup::XdgPopup,
        event: xdg_popup::Event,
        events: &SharedEvents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            xdg_popup::Event::PopupDone => events.lock().unwrap().dismissed += 1,
            _ => panic!("dismissed popup was configured"),
        }
    }
}

delegate_noop!(Probe: xdg_positioner::XdgPositioner);

impl Native {
    fn new(client: &TestClient) -> Self {
        Self::on_surface(client, client.create_surface())
    }

    fn on_surface(client: &TestClient, surface: wl_surface::WlSurface) -> Self {
        let events = SharedEvents::default();
        let xdg = client.probe.xdg.as_ref().unwrap().get_xdg_surface(
            &surface,
            &client.queue.handle(),
            events.clone(),
        );
        let top = xdg.get_toplevel(&client.queue.handle(), events.clone());
        Self {
            surface,
            xdg,
            top,
            events,
        }
    }

    fn id(&self, server: &WaylandServer, client: &TestClient) -> WindowId {
        let id = client.server_surface(server, &self.surface).id();
        server
            .windows()
            .find(|window| window.surface_id() == &id)
            .unwrap()
            .id()
            .clone()
    }

    fn initial(&self, client: &mut TestClient, server: &mut WaylandServer) -> u32 {
        self.surface.commit();
        client.sync(server);
        *self.events.lock().unwrap().serials.last().unwrap()
    }

    fn map(&self, client: &mut TestClient, server: &mut WaylandServer, buffer: &TestBuffer) {
        let serial = self.initial(client, server);
        self.xdg.ack_configure(serial);
        buffer.attach(&self.surface);
        self.surface.commit();
        client.sync(server);
    }

    fn destroy(&self) {
        self.top.destroy();
        self.xdg.destroy();
        self.surface.destroy();
    }
}

fn pixels(client: &TestClient, width: i32) -> TestBuffer {
    let buffer = client.buffer(width, 1, wl_shm::Format::Xrgb8888);
    write_pixels(&buffer.file, 0, &vec![0xff123456; width as usize]);
    buffer
}

#[test]
fn native_window_waits_for_initial_commit_ack_and_buffer_and_keeps_resize_asynchronous() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let native = Native::new(&client);
    native.top.set_title("Editor".into());
    native.top.set_app_id("test.editor".into());
    native.xdg.set_window_geometry(0, 0, 2, 1);
    client.sync(&mut server);
    let id = native.id(&server, &client);
    assert!(!server.window(&id).unwrap().is_mapped());
    assert!(native.events.lock().unwrap().serials.is_empty());
    assert!(server.window(&id).unwrap().geometry_hint().is_none());
    assert!(server.configure_window(&id, (2, 1).into()).is_none());
    client.sync(&mut server);
    assert!(native.events.lock().unwrap().serials.is_empty());
    let serial = native.initial(&mut client, &mut server);
    assert_eq!(native.events.lock().unwrap().sizes, [(2, 1)]);
    mode::assert_capabilities(&native.events.lock().unwrap().capabilities[0]);
    assert_eq!(
        native.events.lock().unwrap().states,
        [(xdg_toplevel::State::Suspended as u32)
            .to_ne_bytes()
            .to_vec()]
    );
    native.xdg.ack_configure(serial);
    client.sync(&mut server);
    assert!(!server.window(&id).unwrap().is_mapped());
    let mut renderer = PixmanRenderer::new().unwrap();
    assert!(
        server
            .window_render_elements(&id, &mut renderer, (0.0, 0.0).into(), 1.0.into())
            .unwrap()
            .is_empty()
    );
    let first = pixels(&client, 2);
    first.attach(&native.surface);
    native.surface.commit();
    client.sync(&mut server);
    let window = server.window(&id).unwrap();
    assert!(window.is_mapped());
    assert_eq!(window.title().as_deref(), Some("Editor"));
    assert_eq!(window.app_id().as_deref(), Some("test.editor"));
    assert_eq!(
        window.geometry_hint(),
        Some(Rectangle::from_size((2, 1).into()))
    );
    let old = server
        .window_render_elements(&id, &mut renderer, (0.0, 0.0).into(), 1.0.into())
        .unwrap();
    let serial = server.configure_window(&id, (3, 1).into()).unwrap();
    client.sync(&mut server);
    native.xdg.ack_configure(serial.into());
    client.sync(&mut server);
    assert_eq!(
        server
            .surface_content(server.window(&id).unwrap().surface_id())
            .unwrap()
            .view
            .dst
            .w,
        2
    );
    let second = pixels(&client, 3);
    second.attach(&native.surface);
    native.xdg.set_window_geometry(0, 0, 3, 1);
    native.surface.commit();
    client.sync(&mut server);
    assert_eq!(
        server.window(&id).unwrap().geometry_hint(),
        Some(Rectangle::from_size((3, 1).into()))
    );
    assert_eq!(render_pixels(&mut renderer, &old[0]), [0xff123456; 2]);
    assert!(server.close_window(&id));
    client.sync(&mut server);
    assert_eq!(native.events.lock().unwrap().closes, 1);
    assert!(server.window(&id).unwrap().is_mapped());
    native.destroy();
    client.sync(&mut server);
    assert!(server.window(&id).is_none());
    assert!(!server.close_window(&id));
    assert_eq!(first.releases(), 0);
    drop(old);
    client.sync(&mut server);
    assert_eq!(first.releases(), 1);
}

#[test]
fn unmap_requires_a_fresh_initial_commit_and_resets_window_metadata() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let native = Native::new(&client);
    native.top.set_title("Old".into());
    native.top.set_app_id("old.app".into());
    native.top.set_min_size(1, 1);
    native.top.set_max_size(4, 3);
    native.xdg.set_window_geometry(0, 0, 1, 1);
    let buffer = pixels(&client, 1);
    native.map(&mut client, &mut server, &buffer);
    let id = native.id(&server, &client);
    let configures = native.events.lock().unwrap().serials.len();
    native.surface.attach(None, 0, 0);
    native.surface.commit();
    client.sync(&mut server);
    let window = server.window(&id).unwrap();
    assert!(!window.is_mapped());
    assert!(window.title().is_none());
    assert!(window.app_id().is_none());
    // xdg_surface geometry persists; the toplevel's own attributes reset.
    assert_eq!(
        window.geometry_hint(),
        Some(Rectangle::from_size((1, 1).into()))
    );
    let limits = smithay::wayland::compositor::with_states(
        server.surface(window.surface_id()).unwrap(),
        |states| {
            let mut cache = states
                .cached_state
                .get::<smithay::wayland::shell::xdg::SurfaceCachedState>();
            let current = cache.current();
            (current.min_size, current.max_size)
        },
    );
    assert_eq!(limits, ((0, 0).into(), (0, 0).into()));
    assert_eq!(native.events.lock().unwrap().serials.len(), configures);
    let serial = native.initial(&mut client, &mut server);
    assert_eq!(native.events.lock().unwrap().serials.len(), configures + 1);
    native.xdg.ack_configure(serial);
    buffer.attach(&native.surface);
    native.surface.commit();
    client.sync(&mut server);
    assert!(server.window(&id).unwrap().is_mapped());
}

#[test]
fn role_recreation_stale_ids_disconnect_and_shutdown_do_not_cross_window_boundaries() {
    let mut server = WaylandServer::new().unwrap();
    let mut first = TestClient::connect(&mut server);
    let mut second = TestClient::connect(&mut server);
    let old = Native::new(&first);
    let survivor = Native::new(&second);
    first.sync(&mut server);
    second.sync(&mut server);
    let old_id = old.id(&server, &first);
    let surviving_id = survivor.id(&server, &second);
    assert_eq!(old.top.id().protocol_id(), survivor.top.id().protocol_id());
    assert_ne!(old_id, surviving_id);
    old.top.destroy();
    old.xdg.destroy();
    let replacement = Native::on_surface(&first, old.surface.clone());
    replacement.top.set_title("New role".into());
    first.sync(&mut server);
    let new_id = replacement.id(&server, &first);
    assert_eq!(
        server.window(&new_id).unwrap().title().as_deref(),
        Some("New role")
    );
    assert_eq!(old.surface, replacement.surface);
    assert_ne!(old_id, new_id);
    assert!(server.window(&old_id).is_none());
    assert!(!server.close_window(&old_id));
    assert!(server.window(&new_id).is_some());
    assert!(server.window(&surviving_id).is_some());
    first.disconnect(&mut server);
    assert!(server.window(&new_id).is_none());
    assert!(server.window(&surviving_id).is_some());
    server.shutdown().unwrap();
    assert_eq!(server.windows().len(), 0);
}

#[test]
fn mapping_order_tracks_live_commits_without_placement_policy_or_an_output() {
    let mut server = WaylandServer::new().unwrap();
    let mut first = TestClient::connect(&mut server);
    let mut second = TestClient::connect(&mut server);
    let a = Native::new(&first);
    let b = Native::new(&second);
    let first_buffer = pixels(&first, 1);
    let second_buffer = pixels(&second, 1);
    b.map(&mut second, &mut server, &second_buffer);
    a.map(&mut first, &mut server, &first_buffer);
    let a_id = a.id(&server, &first);
    let b_id = b.id(&server, &second);
    let ids = |server: &WaylandServer| {
        server
            .mapped_windows()
            .map(|window| window.id().clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&server), [b_id.clone(), a_id.clone()]);
    assert!(server.place_window(&a_id, (30, 40).into()));
    assert!(server.place_window(&b_id, (10, 20).into()));
    assert!(server.raise_window(&a_id));
    assert!(server.set_window_minimized(&b_id, true));
    assert_eq!(ids(&server), [b_id.clone(), a_id.clone()]);
    let old_mapping = server.window(&b_id).unwrap().mapping_order().unwrap();
    b.surface.attach(None, 0, 0);
    b.surface.commit();
    second.sync(&mut server);
    assert_eq!(ids(&server), std::slice::from_ref(&a_id));
    b.map(&mut second, &mut server, &second_buffer);
    assert_eq!(ids(&server), [a_id.clone(), b_id.clone()]);
    assert!(server.window(&b_id).unwrap().mapping_order().unwrap() > old_mapping);

    a.surface.attach(None, 0, 0);
    a.surface.commit();
    a.top.destroy();
    a.xdg.destroy();
    first.sync(&mut server);
    let replacement = Native::on_surface(&first, a.surface.clone());
    replacement.map(&mut first, &mut server, &first_buffer);
    let replacement_id = replacement.id(&server, &first);
    assert_ne!(replacement_id, a_id);
    assert_eq!(ids(&server), [b_id.clone(), replacement_id]);
    replacement.destroy();
    first.sync(&mut server);
    assert_eq!(ids(&server), std::slice::from_ref(&b_id));
    let last = Native::new(&first);
    last.map(&mut first, &mut server, &first_buffer);
    let last_id = last.id(&server, &first);
    assert_eq!(ids(&server), [b_id.clone(), last_id]);
    first.disconnect(&mut server);
    assert_eq!(ids(&server), [b_id]);
    server.shutdown().unwrap();
    assert_eq!(server.mapped_windows().len(), 0);
}

#[test]
fn malformed_native_requests_disconnect_only_the_offender_with_the_standard_error() {
    let mut server = WaylandServer::new().unwrap();
    let mut healthy = TestClient::connect(&mut server);
    let survivor = Native::new(&healthy);
    let buffer = pixels(&healthy, 1);
    survivor.map(&mut healthy, &mut server, &buffer);
    let survivor_id = survivor.id(&server, &healthy);
    for case in 0..3 {
        let mut bad = TestClient::connect(&mut server);
        let native = Native::new(&bad);
        let buffer = pixels(&bad, 1);
        let expected = match case {
            0 => {
                buffer.attach(&native.surface);
                native.surface.commit();
                xdg_surface::Error::UnconfiguredBuffer
            }
            1 => {
                native.xdg.ack_configure(u32::MAX);
                xdg_surface::Error::InvalidSerial
            }
            _ => {
                native.xdg.destroy();
                xdg_surface::Error::DefunctRoleObject
            }
        };
        bad.connection.flush().unwrap();
        server.dispatch().unwrap();
        assert!(bad.data.upgrade().is_none());
        assert!(bad.queue.blocking_dispatch(&mut bad.probe).is_err());
        let error = bad.connection.protocol_error().unwrap();
        // A destructor removes the proxy's client-side interface metadata.
        if case != 2 {
            assert_eq!(error.object_interface, "xdg_surface");
        }
        assert_eq!(error.code, expected as u32);
        healthy.sync(&mut server);
        assert!(server.window(&survivor_id).unwrap().is_mapped());
    }
}

#[test]
fn popups_are_dismissed_and_window_modes_without_an_output_are_denied() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let parent = Native::new(&client);
    let buffer = pixels(&client, 1);
    parent.map(&mut client, &mut server, &buffer);
    let surface = client.create_surface();
    let events = SharedEvents::default();
    let base = client.probe.xdg.as_ref().unwrap();
    let xdg = base.get_xdg_surface(&surface, &client.queue.handle(), events.clone());
    let positioner = base.create_positioner(&client.queue.handle(), ());
    positioner.set_size(1, 1);
    positioner.set_anchor_rect(0, 0, 1, 1);
    let popup = xdg.get_popup(
        Some(&parent.xdg),
        &positioner,
        &client.queue.handle(),
        events.clone(),
    );
    surface.commit();
    client.sync(&mut server);
    assert_eq!(events.lock().unwrap().dismissed, 1);
    assert!(events.lock().unwrap().serials.is_empty());
    assert_eq!(server.windows().len(), 1);
    popup.destroy();
    xdg.destroy();
    surface.destroy();
    positioner.destroy();
    client.sync(&mut server);
    let before = parent.events.lock().unwrap().serials.len();
    parent.top.set_maximized();
    parent.top.unset_maximized();
    parent.top.set_fullscreen(None);
    parent.top.unset_fullscreen();
    client.sync(&mut server);
    let events = parent.events.lock().unwrap();
    assert_eq!(events.serials.len(), before + 4);
    assert!(events.states.iter().all(|states| {
        states.as_slice() == (xdg_toplevel::State::Suspended as u32).to_ne_bytes()
    }));
}

#[test]
fn stale_configures_from_before_unmap_cannot_authorize_a_new_buffer() {
    let mut server = WaylandServer::new().unwrap();
    for send_fresh_initial in [false, true] {
        let mut client = TestClient::connect(&mut server);
        let native = Native::new(&client);
        let buffer = pixels(&client, 1);
        native.map(&mut client, &mut server, &buffer);
        let id = native.id(&server, &client);
        let old = server.configure_window(&id, (2, 1).into()).unwrap();
        client.sync(&mut server);
        native.surface.attach(None, 0, 0);
        native.surface.commit();
        client.sync(&mut server);
        if send_fresh_initial {
            native.initial(&mut client, &mut server);
        }
        native.xdg.ack_configure(old.into());
        buffer.attach(&native.surface);
        native.surface.commit();
        client.connection.flush().unwrap();
        server.dispatch().unwrap();
        assert!(server.window(&id).is_none());
        assert!(client.queue.blocking_dispatch(&mut client.probe).is_err());
        let error = client.connection.protocol_error().unwrap();
        assert_eq!(error.object_interface, "xdg_surface");
        assert_eq!(error.code, xdg_surface::Error::UnconfiguredBuffer as u32);
    }
}

#[test]
fn role_creation_rejects_existing_buffers_and_duplicate_roles_and_invalid_size_limits() {
    let mut server = WaylandServer::new().unwrap();
    for case in 0..5 {
        let mut client = TestClient::connect(&mut server);
        let buffer = pixels(&client, 1);
        let (interface, code) = if case < 2 {
            let surface = client.create_surface();
            buffer.attach(&surface);
            if case == 1 {
                surface.commit();
                client.sync(&mut server);
            }
            let _ = Native::on_surface(&client, surface);
            (
                "xdg_wm_base",
                xdg_wm_base::Error::InvalidSurfaceState as u32,
            )
        } else {
            let native = Native::new(&client);
            match case {
                2 => {
                    let _ = native
                        .xdg
                        .get_toplevel(&client.queue.handle(), native.events.clone());
                    ("xdg_surface", xdg_surface::Error::AlreadyConstructed as u32)
                }
                3 => {
                    native.top.set_min_size(3, 1);
                    native.top.set_max_size(2, 1);
                    native.surface.commit();
                    ("xdg_toplevel", xdg_toplevel::Error::InvalidSize as u32)
                }
                _ => {
                    native.top.set_parent(Some(&native.top));
                    ("xdg_toplevel", xdg_toplevel::Error::InvalidParent as u32)
                }
            }
        };
        client.connection.flush().unwrap();
        server.dispatch().unwrap();
        assert!(client.data.upgrade().is_none());
        assert!(client.queue.blocking_dispatch(&mut client.probe).is_err());
        let error = client.connection.protocol_error().unwrap();
        assert_eq!(error.object_interface, interface);
        assert_eq!(error.code, code);
        assert_eq!(server.windows().len(), 0);
    }
}

#[test]
fn parent_unmap_and_role_destruction_reparent_children_without_restoring_old_relationships() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let grand = Native::new(&client);
    let parent = Native::new(&client);
    let child = Native::new(&client);
    let grand_buffer = pixels(&client, 1);
    let parent_buffer = pixels(&client, 1);
    let child_buffer = pixels(&client, 1);
    grand.map(&mut client, &mut server, &grand_buffer);
    parent.map(&mut client, &mut server, &parent_buffer);
    child.map(&mut client, &mut server, &child_buffer);
    let grand_id = grand.id(&server, &client);
    let parent_id = parent.id(&server, &client);
    let child_id = child.id(&server, &client);
    child.top.set_parent(None);
    child.top.set_parent(None);
    parent.top.set_parent(Some(&grand.top));
    child.top.set_parent(Some(&parent.top));
    child.top.set_parent(Some(&parent.top));
    client.sync(&mut server);
    assert_eq!(server.window(&child_id).unwrap().parent(), Some(&parent_id));
    parent.surface.attach(None, 0, 0);
    parent.surface.commit();
    client.sync(&mut server);
    assert_eq!(server.window(&child_id).unwrap().parent(), Some(&grand_id));
    parent.map(&mut client, &mut server, &parent_buffer);
    assert_eq!(server.window(&child_id).unwrap().parent(), Some(&grand_id));
    grand.top.destroy();
    client.sync(&mut server);
    assert!(server.window(&grand_id).is_none());
    assert!(server.window(&child_id).unwrap().parent().is_none());
    assert!(server.window(&child_id).unwrap().is_mapped());
    let unmapped = Native::new(&client);
    child.top.set_parent(Some(&unmapped.top));
    client.sync(&mut server);
    assert!(server.window(&child_id).unwrap().parent().is_none());
    child.surface.destroy();
    child.top.set_parent(Some(&parent.top));
    client.sync(&mut server);
    assert!(server.window(&child_id).is_none());
}

#[test]
fn blocked_buffer_commits_do_not_map_windows_until_the_effective_commit() {
    use smithay::wayland::compositor::{Barrier, add_blocker};
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let native = Native::new(&client);
    let serial = native.initial(&mut client, &mut server);
    let id = native.id(&server, &client);
    server.take_output_update();
    let barrier = Barrier::new(false);
    add_blocker(
        &client.server_surface(&server, &native.surface),
        barrier.clone(),
    );
    native.xdg.ack_configure(serial);
    let buffer = pixels(&client, 1);
    buffer.attach(&native.surface);
    native.surface.commit();
    client.sync(&mut server);
    assert!(!server.window(&id).unwrap().is_mapped());
    assert!(!server.take_output_update());
    barrier.signal();
    let data = client.data.upgrade().unwrap();
    let dh = server.display.handle();
    data.downcast_ref::<ClientState>()
        .unwrap()
        .compositor
        .blocker_cleared(&mut server.state, &dh);
    assert!(server.window(&id).unwrap().is_mapped());
    assert!(server.take_output_update());
}

fn composed_callbacks(
    server: &WaylandServer,
    id: &WindowId,
    renderer: &mut PixmanRenderer,
) -> FrameCallbacks {
    use crate::composition::{OutputCompositor, OutputGeometry};
    let elements = server
        .window_render_elements(id, renderer, (0.0, 0.0).into(), 1.0.into())
        .unwrap();
    let mut image = renderer
        .create_buffer(Fourcc::Argb8888, (1, 1).into())
        .unwrap();
    let mut target = renderer.bind(&mut image).unwrap();
    let mut output = OutputCompositor::new(OutputGeometry {
        size: (1, 1).into(),
        scale: 1.0.into(),
        transform: Transform::Normal,
    });
    let result = output
        .render(
            renderer,
            &mut target,
            0,
            &elements,
            Color32F::new(0.0, 0.0, 0.0, 1.0),
        )
        .unwrap();
    result.sync.wait().unwrap();
    server.capture_frame_callbacks(server.window(id).unwrap().surface_id(), &result.states)
}

#[test]
fn callbacks_from_a_destroyed_role_cannot_pace_a_recreated_window_on_the_same_surface() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let native = Native::new(&client);
    let buffer = pixels(&client, 1);
    let old_hint = Arc::new(AtomicBool::new(false));
    native
        .surface
        .frame(&client.queue.handle(), old_hint.clone());
    native.map(&mut client, &mut server, &buffer);
    let id = native.id(&server, &client);
    let mut renderer = PixmanRenderer::new().unwrap();
    let destroyed = composed_callbacks(&server, &id, &mut renderer);
    let stale = composed_callbacks(&server, &id, &mut renderer);
    native.top.destroy();
    client.sync(&mut server);
    assert_eq!(
        server.send_frame_callbacks(destroyed, Duration::from_millis(1)),
        0
    );
    native.xdg.destroy();
    native.surface.attach(None, 0, 0);
    native.surface.commit();
    client.sync(&mut server);
    let fresh = Native::on_surface(&client, native.surface.clone());
    let new_hint = Arc::new(AtomicBool::new(false));
    fresh
        .surface
        .frame(&client.queue.handle(), new_hint.clone());
    fresh.map(&mut client, &mut server, &buffer);
    assert_eq!(
        server.send_frame_callbacks(stale, Duration::from_millis(2)),
        0
    );
    client.sync(&mut server);
    assert!(!old_hint.load(Ordering::Relaxed));
    assert!(!new_hint.load(Ordering::Relaxed));
    let current = composed_callbacks(&server, &fresh.id(&server, &client), &mut renderer);
    assert_eq!(
        server.send_frame_callbacks(current, Duration::from_millis(3)),
        2
    );
    client.sync(&mut server);
    assert!(old_hint.load(Ordering::Relaxed));
    assert!(new_hint.load(Ordering::Relaxed));
}
