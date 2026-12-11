use std::{
    fs,
    net::Shutdown,
    os::fd::AsRawFd,
    path::PathBuf,
    sync::{
        Weak,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use smithay::{
    reexports::wayland_server::backend::ClientId,
    wayland::compositor::{get_children, get_parent},
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop,
    protocol::{
        wl_buffer, wl_callback, wl_compositor, wl_registry, wl_seat, wl_shm, wl_shm_pool,
        wl_subcompositor, wl_subsurface, wl_surface,
    },
};
use wayland_protocols::{
    wp::{
        alpha_modifier::v1::client::{wp_alpha_modifier_surface_v1, wp_alpha_modifier_v1},
        commit_timing::v1::client::{wp_commit_timer_v1, wp_commit_timing_manager_v1},
        content_type::v1::client::{wp_content_type_manager_v1, wp_content_type_v1},
        cursor_shape::v1::client::wp_cursor_shape_manager_v1,
        fifo::v1::client::{wp_fifo_manager_v1, wp_fifo_v1},
        fractional_scale::v1::client::{wp_fractional_scale_manager_v1, wp_fractional_scale_v1},
        keyboard_shortcuts_inhibit::zv1::client::zwp_keyboard_shortcuts_inhibit_manager_v1 as shortcut_manager,
        single_pixel_buffer::v1::client::wp_single_pixel_buffer_manager_v1,
        tearing_control::v1::client::{wp_tearing_control_manager_v1, wp_tearing_control_v1},
        viewporter::client::{wp_viewport, wp_viewporter},
    },
    xdg::{
        dialog::v1::client::{xdg_dialog_v1, xdg_wm_dialog_v1},
        foreign::zv2::client::{zxdg_exporter_v2, zxdg_importer_v2},
        shell::client::xdg_wm_base,
        system_bell::v1::client::xdg_system_bell_v1,
    },
};

use super::*;

mod fixes;
mod foreign_toplevel;
mod gamma;
mod output_management;
mod toplevel_management;
mod workspace;

struct TestClient {
    connection: Connection,
    queue: EventQueue<Probe>,
    probe: Probe,
    socket: UnixStream,
    id: ClientId,
    data: Weak<dyn ClientData>,
    server_socket: PathBuf,
}

#[derive(Default)]
struct Probe {
    compositor: Option<wl_compositor::WlCompositor>,
    subcompositor: Option<wl_subcompositor::WlSubcompositor>,
    shm: Option<wl_shm::WlShm>,
    single_pixel: Option<wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1>,
    alpha_modifier: Option<wp_alpha_modifier_v1::WpAlphaModifierV1>,
    content_type: Option<wp_content_type_manager_v1::WpContentTypeManagerV1>,
    commit_timing: Option<wp_commit_timing_manager_v1::WpCommitTimingManagerV1>,
    fifo: Option<wp_fifo_manager_v1::WpFifoManagerV1>,
    tearing: Option<wp_tearing_control_manager_v1::WpTearingControlManagerV1>,
    formats: Vec<wl_shm::Format>,
    viewporter: Option<wp_viewporter::WpViewporter>,
    fractional_scale: Option<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1>,
    xdg: Option<xdg_wm_base::XdgWmBase>,
    system_bell: Option<xdg_system_bell_v1::XdgSystemBellV1>,
    decorations: Option<wayland_protocols::xdg::decoration::zv1::client::zxdg_decoration_manager_v1::ZxdgDecorationManagerV1>,
    kde_decorations: Option<wayland_protocols_misc::server_decoration::client::org_kde_kwin_server_decoration_manager::OrgKdeKwinServerDecorationManager>,
    kde_default_modes: Vec<wayland_protocols_misc::server_decoration::client::org_kde_kwin_server_decoration_manager::Mode>,
    dialogs: Option<xdg_wm_dialog_v1::XdgWmDialogV1>,
    xdg_exporter: Option<zxdg_exporter_v2::ZxdgExporterV2>,
    xdg_importer: Option<zxdg_importer_v2::ZxdgImporterV2>,
    seat: Option<wl_seat::WlSeat>,
    seat_global: Option<u32>,
    cursor_shapes: Option<wp_cursor_shape_manager_v1::WpCursorShapeManagerV1>,
    cursor_shape_global: Option<u32>,
    shortcuts: Option<shortcut_manager::ZwpKeyboardShortcutsInhibitManagerV1>,
    seat_name: Option<String>,
    seat_caps: Option<wl_seat::Capability>,
    xwayland_shell_seen: bool,
    xwayland_keyboard_grab_seen: bool,
}

fn roundtrip(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    probe: &mut Probe,
    mut dispatch: impl FnMut(),
) {
    let done = Arc::new(AtomicBool::new(false));
    connection.display().sync(&queue.handle(), done.clone());
    let deadline = Instant::now() + Duration::from_secs(2);
    while !done.load(Ordering::Relaxed) {
        connection.flush().unwrap();
        dispatch();
        queue.dispatch_pending(probe).unwrap();
        if done.load(Ordering::Relaxed) {
            break;
        }
        let Some(read) = queue.prepare_read() else {
            continue;
        };
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .expect("Wayland roundtrip timed out");
        let fd = read.connection_fd();
        let mut fds = [PollFd::new(&fd, PollFlags::IN)];
        assert_ne!(
            poll(&mut fds, Some(&Timespec::try_from(remaining).unwrap())).unwrap(),
            0,
            "Wayland roundtrip timed out"
        );
        read.read().unwrap();
        queue.dispatch_pending(probe).unwrap();
    }
}

impl TestClient {
    fn connect(server: &mut WaylandServer) -> Self {
        let mut client = Self::attach(server);
        client.sync(server);
        client
    }

    fn attach(server: &mut WaylandServer) -> Self {
        let (server_socket, socket) = UnixStream::pair().unwrap();
        Self::from_sockets(server, server_socket, socket)
    }

    fn from_sockets(
        server: &mut WaylandServer,
        server_socket: UnixStream,
        socket: UnixStream,
    ) -> Self {
        let server_socket_identity =
            fs::read_link(format!("/proc/self/fd/{}", server_socket.as_raw_fd())).unwrap();
        let client = server.insert_client(server_socket).unwrap();
        let data = Arc::downgrade(
            &server
                .display
                .handle()
                .backend_handle()
                .get_client_data(client.id())
                .unwrap(),
        );
        let connection = Connection::from_socket(socket.try_clone().unwrap()).unwrap();
        let queue = connection.new_event_queue();
        connection.display().get_registry(&queue.handle(), ());
        Self {
            connection,
            queue,
            probe: Probe::default(),
            socket,
            id: client.id(),
            data,
            server_socket: server_socket_identity,
        }
    }

    fn sync(&mut self, server: &mut WaylandServer) {
        self.sync_with(|| {
            server.dispatch().unwrap();
        });
    }

    fn sync_with(&mut self, mut dispatch: impl FnMut()) {
        roundtrip(
            &self.connection,
            &mut self.queue,
            &mut self.probe,
            &mut dispatch,
        );
    }

    fn create_surface(&self) -> wl_surface::WlSurface {
        self.probe
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&self.queue.handle(), ())
    }

    fn subsurface(
        &self,
        child: &wl_surface::WlSurface,
        parent: &wl_surface::WlSurface,
    ) -> wl_subsurface::WlSubsurface {
        self.probe.subcompositor.as_ref().unwrap().get_subsurface(
            child,
            parent,
            &self.queue.handle(),
            (),
        )
    }

    fn server_surface(&self, server: &WaylandServer, surface: &wl_surface::WlSurface) -> WlSurface {
        server
            .surfaces()
            .find(|candidate| {
                candidate.id().protocol_id() == surface.id().protocol_id()
                    && candidate.client().unwrap().id() == self.id
            })
            .unwrap()
            .clone()
    }

    fn disconnect(&self, server: &mut WaylandServer) {
        self.socket.shutdown(Shutdown::Both).unwrap();
        server.dispatch().unwrap();
        assert!(
            self.data.upgrade().is_none(),
            "disconnected client data was retained"
        );
        self.assert_server_socket_closed();
    }

    fn assert_server_socket_closed(&self) {
        for entry in fs::read_dir("/proc/self/fd").unwrap() {
            match fs::read_link(entry.unwrap().path()) {
                Ok(target) => assert_ne!(target, self.server_socket, "server socket was retained"),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => panic!("cannot inspect file descriptor: {error}"),
            }
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for Probe {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "xdg_system_bell_v1" => {
                    assert_eq!(version, 1);
                    state.system_bell = Some(registry.bind(name, 1, qh, ()));
                }
                "zxdg_decoration_manager_v1" => {
                    assert_eq!(version, 1);
                    state.decorations = Some(registry.bind(name, 1, qh, ()));
                }
                "org_kde_kwin_server_decoration_manager" => {
                    assert_eq!(version, 1);
                    state.kde_decorations = Some(registry.bind(name, 1, qh, ()));
                }
                "xwayland_shell_v1" => state.xwayland_shell_seen = true,
                "zwp_xwayland_keyboard_grab_manager_v1" => {
                    state.xwayland_keyboard_grab_seen = true
                }
                "wl_compositor" => state.compositor = Some(registry.bind(name, 5, qh, ())),
                "wl_subcompositor" => state.subcompositor = Some(registry.bind(name, 1, qh, ())),
                "wl_shm" => state.shm = Some(registry.bind(name, 2, qh, ())),
                "wp_single_pixel_buffer_manager_v1" => {
                    assert_eq!(version, 1);
                    state.single_pixel = Some(registry.bind(name, 1, qh, ()));
                }
                "wp_alpha_modifier_v1" => {
                    assert_eq!(version, 1);
                    state.alpha_modifier = Some(registry.bind(name, 1, qh, ()));
                }
                "wp_content_type_manager_v1" => {
                    assert_eq!(version, 1);
                    state.content_type = Some(registry.bind(name, 1, qh, ()));
                }
                "wp_commit_timing_manager_v1" => {
                    assert_eq!(version, 1);
                    state.commit_timing = Some(registry.bind(name, 1, qh, ()));
                }
                "wp_fifo_manager_v1" => {
                    assert_eq!(version, 1);
                    state.fifo = Some(registry.bind(name, 1, qh, ()));
                }
                "wp_tearing_control_manager_v1" => {
                    assert_eq!(version, 1);
                    state.tearing = Some(registry.bind(name, 1, qh, ()));
                }
                "wp_viewporter" => {
                    assert_eq!(version, 1);
                    state.viewporter = Some(registry.bind(name, 1, qh, ()));
                }
                "wp_fractional_scale_manager_v1" => {
                    assert_eq!(version, 1);
                    state.fractional_scale = Some(registry.bind(name, 1, qh, ()));
                }
                "wp_cursor_shape_manager_v1" => {
                    assert_eq!(version, 2);
                    state.cursor_shape_global = Some(name);
                    state.cursor_shapes = Some(registry.bind(name, 2, qh, ()));
                }
                "xdg_wm_base" => state.xdg = Some(registry.bind(name, 7, qh, ())),
                "xdg_wm_dialog_v1" => {
                    assert_eq!(version, 1);
                    state.dialogs = Some(registry.bind(name, 1, qh, ()));
                }
                "zxdg_exporter_v2" => {
                    assert_eq!(version, 1);
                    state.xdg_exporter = Some(registry.bind(name, 1, qh, ()));
                }
                "zxdg_importer_v2" => {
                    assert_eq!(version, 1);
                    state.xdg_importer = Some(registry.bind(name, 1, qh, ()));
                }
                "wl_seat" => {
                    state.seat_global = Some(name);
                    state.seat = Some(registry.bind(name, 9, qh, ()));
                }
                "zwp_keyboard_shortcuts_inhibit_manager_v1" => {
                    assert_eq!(version, 1);
                    state.shortcuts = Some(registry.bind(name, 1, qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_shm::WlShm, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &wl_shm::WlShm,
        event: wl_shm::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_shm::Event::Format { format } = event {
            state.formats.push(format.into_result().unwrap());
        }
    }
}

impl Dispatch<wl_buffer::WlBuffer, Arc<AtomicUsize>> for Probe {
    fn event(
        _: &mut Self,
        _: &wl_buffer::WlBuffer,
        _: wl_buffer::Event,
        releases: &Arc<AtomicUsize>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        releases.fetch_add(1, Ordering::Relaxed);
    }
}

impl Dispatch<wl_callback::WlCallback, Arc<AtomicBool>> for Probe {
    fn event(
        _: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        done: &Arc<AtomicBool>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        done.store(true, Ordering::Relaxed);
    }
}

delegate_noop!(Probe: wl_compositor::WlCompositor);
delegate_noop!(Probe: wl_subcompositor::WlSubcompositor);
delegate_noop!(Probe: wl_surface::WlSurface);
delegate_noop!(Probe: wl_subsurface::WlSubsurface);
delegate_noop!(Probe: wl_shm_pool::WlShmPool);

mod idle;
mod output_power;
mod shm;
mod source;
mod xwayland;

#[test]
fn destroyed_identity_does_not_resolve_after_protocol_id_reuse() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let old = client.create_surface();
    client.sync(&mut server);
    let old_server = client.server_surface(&server, &old);
    let old_id = old_server.id();
    let protocol_id = old.id().protocol_id();

    old.destroy();
    client.sync(&mut server);
    assert!(server.surface(&old_id).is_none());
    assert!(!old_server.is_alive());

    let replacements: Vec<_> = (0..8).map(|_| client.create_surface()).collect();
    client.sync(&mut server);
    let reused = replacements
        .iter()
        .find(|surface| surface.id().protocol_id() == protocol_id)
        .expect("the workload must exercise numerical object-ID reuse");
    let new_server = client.server_surface(&server, reused);
    assert_ne!(old_id, new_server.id());
    assert!(server.surface(&old_id).is_none());
    assert_eq!(server.surface(&new_server.id()), Some(&new_server));
}

#[test]
fn disconnect_cleans_one_client_without_affecting_another() {
    let mut server = WaylandServer::new().unwrap();
    let mut first = TestClient::connect(&mut server);
    let mut second = TestClient::connect(&mut server);
    let first_surface = first.create_surface();
    let second_surface = second.create_surface();
    first.sync(&mut server);
    second.sync(&mut server);
    assert_eq!(
        first_surface.id().protocol_id(),
        second_surface.id().protocol_id()
    );
    let first_id = first.server_surface(&server, &first_surface).id();
    let second_id = second.server_surface(&server, &second_surface).id();
    assert_ne!(first_id, second_id);

    first.disconnect(&mut server);
    assert!(server.surface(&first_id).is_none());
    assert!(server.surface(&second_id).unwrap().is_alive());
    second_surface.commit();
    second.sync(&mut server);
    assert_eq!(server.surfaces().len(), 1);
}

#[test]
fn destroying_parent_detaches_surviving_children() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let parent = client.create_surface();
    let child = client.create_surface();
    let role = client.subsurface(&child, &parent);
    client.sync(&mut server);
    let server_parent = client.server_surface(&server, &parent);
    let server_child = client.server_surface(&server, &child);
    assert_eq!(get_parent(&server_child), Some(server_parent.clone()));

    parent.destroy();
    client.sync(&mut server);
    assert!(server.surface(&server_parent.id()).is_none());
    assert!(get_parent(&server_child).is_none());
    assert!(get_children(&server_parent).is_empty());
    assert!(server.surface(&server_child.id()).unwrap().is_alive());

    role.destroy();
    child.destroy();
    client.sync(&mut server);
    assert_eq!(server.surfaces().len(), 0);
}

#[test]
fn destroying_child_before_its_role_cleans_parent_relationship() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let parent = client.create_surface();
    let child = client.create_surface();
    let role = client.subsurface(&child, &parent);
    client.sync(&mut server);
    let server_parent = client.server_surface(&server, &parent);
    let child_id = client.server_surface(&server, &child).id();

    child.destroy();
    client.sync(&mut server);
    assert!(server.surface(&child_id).is_none());
    assert!(get_children(&server_parent).is_empty());
    role.destroy();
    client.sync(&mut server);
    assert_eq!(server.surfaces().len(), 1);
}

#[test]
fn destroying_subsurface_role_allows_a_new_parent_without_stale_membership() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let first = client.create_surface();
    let second = client.create_surface();
    let child = client.create_surface();
    let role = client.subsurface(&child, &first);
    client.sync(&mut server);
    let server_first = client.server_surface(&server, &first);
    let server_second = client.server_surface(&server, &second);
    let server_child = client.server_surface(&server, &child);

    role.destroy();
    client.sync(&mut server);
    assert!(get_parent(&server_child).is_none());
    assert!(get_children(&server_first).is_empty());

    let _new_role = client.subsurface(&child, &second);
    client.sync(&mut server);
    assert_eq!(get_parent(&server_child), Some(server_second.clone()));
    assert!(get_children(&server_first).is_empty());
    assert_eq!(get_children(&server_second), vec![server_child]);
}

#[test]
fn protocol_error_disconnects_only_the_offending_client() {
    let mut server = WaylandServer::new().unwrap();
    let mut invalid = TestClient::connect(&mut server);
    let mut healthy = TestClient::connect(&mut server);
    let surface = invalid.create_surface();
    let survivor = healthy.create_surface();
    invalid.sync(&mut server);
    healthy.sync(&mut server);
    let removed_id = invalid.server_surface(&server, &surface).id();
    let surviving_id = healthy.server_surface(&server, &survivor).id();

    let _invalid_role = invalid.subsurface(&surface, &surface);
    invalid.connection.flush().unwrap();
    server.dispatch().unwrap();
    assert!(server.surface(&removed_id).is_none());
    assert!(invalid.data.upgrade().is_none());
    survivor.commit();
    healthy.sync(&mut server);
    assert!(server.surface(&surviving_id).unwrap().is_alive());
}

#[test]
fn disconnect_with_undispatched_requests_leaves_no_client_or_surfaces() {
    let mut server = WaylandServer::new().unwrap();
    let client = TestClient::connect(&mut server);
    let parent = client.create_surface();
    let child = client.create_surface();
    let _role = client.subsurface(&child, &parent);
    child.commit();
    parent.commit();
    client.connection.flush().unwrap();

    client.disconnect(&mut server);
    assert_eq!(server.surfaces().len(), 0);
}

#[test]
fn repeated_tree_disconnects_release_surfaces_and_client_data() {
    let mut server = WaylandServer::new().unwrap();
    for _ in 0..256 {
        let mut client = TestClient::connect(&mut server);
        let root = client.create_surface();
        let child = client.create_surface();
        let leaf = client.create_surface();
        let _child_role = client.subsurface(&child, &root);
        let _leaf_role = client.subsurface(&leaf, &child);
        child.commit();
        leaf.commit();
        root.commit();
        client.sync(&mut server);
        assert_eq!(server.surfaces().len(), 3);
        client.disconnect(&mut server);
        assert_eq!(server.surfaces().len(), 0);
    }
}

#[test]
fn dropping_server_closes_client_connections_and_invalidates_resources() {
    let mut server = WaylandServer::new().unwrap();
    let mut client = TestClient::connect(&mut server);
    let surface = client.create_surface();
    client.sync(&mut server);
    let resource = client.server_surface(&server, &surface);

    drop(server);
    assert!(!resource.is_alive());
    assert!(client.data.upgrade().is_none());
    client.assert_server_socket_closed();
    let read = client.queue.prepare_read().unwrap();
    let fd = read.connection_fd();
    let mut fds = [PollFd::new(&fd, PollFlags::IN)];
    assert_ne!(
        poll(
            &mut fds,
            Some(&Timespec {
                tv_sec: 2,
                tv_nsec: 0
            })
        )
        .unwrap(),
        0
    );
    assert!(read.read().is_err());
}

delegate_noop!(Probe: wp_viewporter::WpViewporter);
delegate_noop!(Probe: xdg_system_bell_v1::XdgSystemBellV1);
delegate_noop!(Probe: wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1);
delegate_noop!(Probe: wp_alpha_modifier_v1::WpAlphaModifierV1);
delegate_noop!(Probe: wp_alpha_modifier_surface_v1::WpAlphaModifierSurfaceV1);
delegate_noop!(Probe: wp_content_type_manager_v1::WpContentTypeManagerV1);
delegate_noop!(Probe: wp_content_type_v1::WpContentTypeV1);
delegate_noop!(Probe: wp_commit_timing_manager_v1::WpCommitTimingManagerV1);
delegate_noop!(Probe: wp_commit_timer_v1::WpCommitTimerV1);
delegate_noop!(Probe: xdg_wm_dialog_v1::XdgWmDialogV1);
delegate_noop!(Probe: xdg_dialog_v1::XdgDialogV1);
delegate_noop!(Probe: wp_fifo_manager_v1::WpFifoManagerV1);
delegate_noop!(Probe: wp_fifo_v1::WpFifoV1);
delegate_noop!(Probe: wp_tearing_control_manager_v1::WpTearingControlManagerV1);
delegate_noop!(Probe: wp_tearing_control_v1::WpTearingControlV1);
delegate_noop!(Probe: wp_viewport::WpViewport);
delegate_noop!(Probe: wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1);
