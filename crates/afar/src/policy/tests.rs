use std::{
    fs::File,
    os::{
        fd::AsFd,
        unix::{fs::FileExt, net::UnixStream},
    },
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use afar_core::wayland::{OutputConfiguration, OutputDescription, WindowMode};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fs::{MemfdFlags, memfd_create},
};
use smithay::{
    backend::input::{ButtonState, InputTime, KeyState},
    input::keyboard::Keycode,
    reexports::wayland_server::{Client as ServerClient, Resource},
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop, event_created_child,
    protocol::{
        wl_buffer, wl_callback, wl_compositor, wl_data_device, wl_data_device_manager,
        wl_data_offer, wl_data_source, wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool,
        wl_surface,
    },
};
use wayland_protocols::{
    wp::keyboard_shortcuts_inhibit::zv1::client::{
        zwp_keyboard_shortcuts_inhibit_manager_v1 as manager,
        zwp_keyboard_shortcuts_inhibitor_v1 as inhibitor,
    },
    xdg::{
        decoration::zv1::client::zxdg_decoration_manager_v1::ZxdgDecorationManagerV1,
        dialog::v1::client::{xdg_dialog_v1 as dialog_surface, xdg_wm_dialog_v1 as dialog_manager},
        shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
    },
};

use super::*;

mod admission;
mod agent;
mod app_menu;
mod configuration;
mod control;
mod control_reload;
mod dialog;
mod global_shortcuts;
mod isolation;
mod keyboard_configuration;
mod keyboard_layout;
mod keyboard_operation;
mod layer;
mod layout;
mod minimize;
mod modes;
mod movement;
mod navigation;
mod overview;
mod operations;
mod output_layout;
mod placement;
mod pointer;
mod repeat;
mod resizing;
mod rules;
mod screenshot;
mod scrolling;
mod session_management;
mod spaces;
mod spawn;
mod switching;
mod top_edge;

#[derive(Default)]
struct Probe {
    app_menus: Option<
        afar_protocols::appmenu::client::org_kde_kwin_appmenu_manager::OrgKdeKwinAppmenuManager,
    >,
    native_app_menus:
        Option<afar_protocols::afar_appmenu::client::afar_appmenu_manager_v1::AfarAppmenuManagerV1>,
    sessions: Option<session_management::XdgSessionManagerV1>,
    session_id: Option<String>,
    session_restored: bool,
    toplevel_restored: bool,
    closed: usize,
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    shell: Option<xdg_wm_base::XdgWmBase>,
    decorations: Option<ZxdgDecorationManagerV1>,
    dialogs: Option<dialog_manager::XdgWmDialogV1>,
    seat: Option<wl_seat::WlSeat>,
    button_serial: Option<u32>,
    key_serial: Option<u32>,
    buttons: Vec<(u32, wl_pointer::ButtonState)>,
    shortcuts: Option<manager::ZwpKeyboardShortcutsInhibitManagerV1>,
    inhibition: Vec<bool>,
    sizes: Vec<(i32, i32)>,
    configured_sizes: HashMap<u32, (i32, i32)>,
    resizes: usize,
    toplevel_states: HashMap<u32, Vec<u32>>,
    data_device_manager: Option<wl_data_device_manager::WlDataDeviceManager>,
    dnd_entered: Option<(u32, wl_surface::WlSurface, Option<wl_data_offer::WlDataOffer>)>,
    dnd_drops: usize,
    dnd_source_dropped: usize,
    dnd_source_finished: usize,
    dnd_source_cancelled: usize,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Probe {
    fn event(
        probe: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "afar_appmenu_manager_v1" => {
                    probe.native_app_menus = Some(registry.bind(name, 1, queue, ()))
                }
                "org_kde_kwin_appmenu_manager" => {
                    probe.app_menus = Some(registry.bind(name, version.min(2), queue, ()))
                }
                "wl_compositor" => {
                    probe.compositor = Some(registry.bind(name, version.min(5), queue, ()))
                }
                "wl_shm" => probe.shm = Some(registry.bind(name, 1, queue, ())),
                "xdg_wm_base" => probe.shell = Some(registry.bind(name, version.min(7), queue, ())),
                "zxdg_decoration_manager_v1" => {
                    probe.decorations = Some(registry.bind(name, 1, queue, ()))
                }
                "xdg_session_manager_v1" => {
                    probe.sessions = Some(registry.bind(name, 1, queue, ()))
                }
                "xdg_wm_dialog_v1" => probe.dialogs = Some(registry.bind(name, 1, queue, ())),
                "wl_seat" => probe.seat = Some(registry.bind(name, version.min(9), queue, ())),
                "wl_data_device_manager" => {
                    probe.data_device_manager = Some(registry.bind(name, version.min(3), queue, ()))
                }
                "zwp_keyboard_shortcuts_inhibit_manager_v1" => {
                    probe.shortcuts = Some(registry.bind(name, 1, queue, ()))
                }
                _ => (),
            }
        }
    }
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
impl Dispatch<xdg_surface::XdgSurface, ()> for Probe {
    fn event(
        _: &mut Self,
        surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
        }
    }
}
impl Dispatch<wl_pointer::WlPointer, ()> for Probe {
    fn event(
        probe: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_pointer::Event::Button {
            serial,
            button,
            state,
            ..
        } = event
        {
            probe.button_serial = Some(serial);
            probe.buttons.push((button, state.into_result().unwrap()));
        }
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
delegate_noop!(Probe: ignore wl_shm::WlShm);
delegate_noop!(Probe: wl_shm_pool::WlShmPool);
delegate_noop!(Probe: ignore wl_buffer::WlBuffer);
delegate_noop!(Probe: ignore wl_surface::WlSurface);
delegate_noop!(Probe: ignore wl_seat::WlSeat);
delegate_noop!(Probe: wl_data_device_manager::WlDataDeviceManager);
delegate_noop!(Probe: ignore wl_data_offer::WlDataOffer);
impl Dispatch<wl_data_device::WlDataDevice, ()> for Probe {
    fn event(
        probe: &mut Self,
        _: &wl_data_device::WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::Enter {
                serial,
                surface,
                id,
                ..
            } => probe.dnd_entered = Some((serial, surface, id)),
            wl_data_device::Event::Leave => probe.dnd_entered = None,
            wl_data_device::Event::Drop => probe.dnd_drops += 1,
            _ => (),
        }
    }
    event_created_child!(Probe, wl_data_device::WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (wl_data_offer::WlDataOffer, ())
    ]);
}
impl Dispatch<wl_data_source::WlDataSource, ()> for Probe {
    fn event(
        probe: &mut Self,
        _: &wl_data_source::WlDataSource,
        event: wl_data_source::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_source::Event::DndDropPerformed => probe.dnd_source_dropped += 1,
            wl_data_source::Event::DndFinished => probe.dnd_source_finished += 1,
            wl_data_source::Event::Cancelled => probe.dnd_source_cancelled += 1,
            _ => (),
        }
    }
}
impl Dispatch<xdg_toplevel::XdgToplevel, ()> for Probe {
    fn event(
        probe: &mut Self,
        toplevel: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Close = event {
            probe.closed += 1;
        }
        if let xdg_toplevel::Event::Configure {
            width,
            height,
            states,
        } = event
        {
            probe.sizes.push((width, height));
            if probe
                .configured_sizes
                .insert(toplevel.id().protocol_id(), (width, height))
                != Some((width, height))
            {
                probe.resizes += 1;
            }
            probe.toplevel_states.insert(
                toplevel.id().protocol_id(),
                states
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|bytes| u32::from_ne_bytes(*bytes))
                    .collect(),
            );
        }
    }
}
delegate_noop!(Probe: manager::ZwpKeyboardShortcutsInhibitManagerV1);
delegate_noop!(Probe: dialog_manager::XdgWmDialogV1);
delegate_noop!(Probe: dialog_surface::XdgDialogV1);
impl Dispatch<inhibitor::ZwpKeyboardShortcutsInhibitorV1, ()> for Probe {
    fn event(
        probe: &mut Self,
        _: &inhibitor::ZwpKeyboardShortcutsInhibitorV1,
        event: inhibitor::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        probe.inhibition.push(match event {
            inhibitor::Event::Active => true,
            inhibitor::Event::Inactive => false,
            _ => panic!("unexpected inhibitor event"),
        });
    }
}

struct Client {
    server_client: ServerClient,
    connection: Connection,
    queue: EventQueue<Probe>,
    probe: Probe,
}
struct Native {
    surface: wl_surface::WlSurface,
    _xdg: xdg_surface::XdgSurface,
    top: xdg_toplevel::XdgToplevel,
    id: WindowId,
}
impl Client {
    fn new(server: &mut WaylandServer) -> Self {
        let (server_socket, socket) = UnixStream::pair().unwrap();
        let server_client = server.insert_client(server_socket).unwrap();
        Self::connected(server, server_client, socket)
    }
    fn connected(
        server: &mut WaylandServer,
        server_client: ServerClient,
        socket: UnixStream,
    ) -> Self {
        let connection = Connection::from_socket(socket).unwrap();
        let queue = connection.new_event_queue();
        connection.display().get_registry(&queue.handle(), ());
        let mut client = Self {
            server_client,
            connection,
            queue,
            probe: Probe::default(),
        };
        client.sync(server);
        client
    }
    fn sync(&mut self, server: &mut WaylandServer) {
        let done = Arc::new(AtomicBool::new(false));
        self.connection
            .display()
            .sync(&self.queue.handle(), done.clone());
        let deadline = Instant::now() + Duration::from_secs(2);
        while !done.load(Ordering::Relaxed) {
            self.connection.flush().unwrap();
            server.dispatch().unwrap();
            self.queue.dispatch_pending(&mut self.probe).unwrap();
            if done.load(Ordering::Relaxed) {
                break;
            }
            let Some(read) = self.queue.prepare_read() else {
                continue;
            };
            let fd = read.connection_fd();
            let mut descriptors = [PollFd::new(&fd, PollFlags::IN)];
            let timeout = Timespec::try_from(
                deadline
                    .checked_duration_since(Instant::now())
                    .expect("Wayland roundtrip timed out"),
            )
            .unwrap();
            assert_ne!(poll(&mut descriptors, Some(&timeout)).unwrap(), 0);
            read.read().unwrap();
            self.queue.dispatch_pending(&mut self.probe).unwrap();
        }
    }
    fn commit(
        &mut self,
        server: &mut WaylandServer,
        surface: &wl_surface::WlSurface,
        size: (i32, i32),
    ) {
        let file = File::from(memfd_create(c"afar-policy", MemfdFlags::CLOEXEC).unwrap());
        let length = size.0 * size.1 * 4;
        file.set_len(length as u64).unwrap();
        file.write_all_at(&vec![0xff; length as usize], 0).unwrap();
        let pool = self.probe.shm.as_ref().unwrap().create_pool(
            file.as_fd(),
            length,
            &self.queue.handle(),
            (),
        );
        let buffer = pool.create_buffer(
            0,
            size.0,
            size.1,
            size.0 * 4,
            wl_shm::Format::Xrgb8888,
            &self.queue.handle(),
            (),
        );
        pool.destroy();
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, size.0, size.1);
        surface.commit();
        self.sync(server);
        buffer.destroy();
        self.sync(server);
    }
    fn window(&mut self, server: &mut WaylandServer, size: (i32, i32)) -> Native {
        self.window_with(server, size, |_| {})
    }
    fn window_with(
        &mut self,
        server: &mut WaylandServer,
        size: (i32, i32),
        setup: impl FnOnce(&xdg_toplevel::XdgToplevel),
    ) -> Native {
        let surface = self
            .probe
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&self.queue.handle(), ());
        let xdg =
            self.probe
                .shell
                .as_ref()
                .unwrap()
                .get_xdg_surface(&surface, &self.queue.handle(), ());
        let top = xdg.get_toplevel(&self.queue.handle(), ());
        setup(&top);
        surface.commit();
        self.sync(server);
        self.commit(server, &surface, size);
        let id = server
            .windows()
            .find(|window| {
                window.surface_id().protocol_id() == surface.id().protocol_id()
                    && server
                        .surface(window.surface_id())
                        .unwrap()
                        .client()
                        .unwrap()
                        == self.server_client
            })
            .unwrap()
            .id()
            .clone();
        Native {
            surface,
            _xdg: xdg,
            top,
            id,
        }
    }
}
fn output(server: &mut WaylandServer, size: (i32, i32), scale: f64) {
    let configuration = OutputConfiguration {
        transform: smithay::utils::Transform::Normal,
        refresh_millihertz: 0,
        size: size.into(),
        scale,
        location: (0, 0).into(),
    };
    if server.output_configuration().is_some() {
        server.configure_output(&server.output_identity().unwrap(), configuration);
    } else {
        server.publish_output(OutputDescription::nested(), configuration);
    }
}

fn interaction_settings() -> crate::config::Settings {
    crate::config::Settings::parse(
        std::path::Path::new("<interaction-test>"),
        include_str!("../../tests/direct_session/bindings.kdl"),
    )
    .unwrap()
}

fn chord(server: &mut WaylandServer, policy: &mut DesktopPolicy, keys: &[u32]) {
    for state in [KeyState::Pressed, KeyState::Released] {
        for key in keys {
            server.keyboard_key(Keycode::new(key + 8), state, InputTime::now());
            policy.dispatch_shortcuts(server).unwrap();
        }
    }
}

#[test]
fn output_shrink_recovers_existing_windows_without_changing_focus_or_stacking() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, interaction_settings()).unwrap();
    output(&mut server, (1000, 700), 1.);
    let mut client = Client::new(&mut server);
    let first = client.window(&mut server, (200, 120));
    let large = client.window(&mut server, (500, 300));
    policy.reconcile_windows(&mut server, true);
    server.place_window(&first.id, (700, 400).into());
    server.place_window(&large.id, (500, 350).into());
    let stacking: Vec<_> = server
        .stacked_windows()
        .map(|window| window.id().clone())
        .collect();
    let focus = server.keyboard_focus().cloned();
    output(&mut server, (600, 375), 1.5);
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        server.window(&first.id).unwrap().location(),
        Some((200, 130).into())
    );
    assert_eq!(
        server.window(&large.id).unwrap().location(),
        Some((0, 0).into())
    );
    assert_eq!(
        server.window(&large.id).unwrap().geometry().unwrap().size,
        (500, 300).into()
    );
    assert_eq!(
        server
            .stacked_windows()
            .map(|window| window.id().clone())
            .collect::<Vec<_>>(),
        stacking
    );
    assert_eq!(server.keyboard_focus(), focus.as_ref());
    assert_eq!(
        server.window_under((10., 10.).into()).unwrap().window,
        large.id
    );
    // Ordinary client redraws and user movement do not continuously re-tile floating windows.
    server.place_window(&first.id, (250, 170).into());
    client.commit(&mut server, &first.surface, (200, 120));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        server.window(&first.id).unwrap().location(),
        Some((250, 170).into())
    );
}

#[test]
fn output_recovery_waits_for_grabs_resize_commits_and_floating_restore() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, interaction_settings()).unwrap();
    output(&mut server, (1000, 700), 1.);
    let mut client = Client::new(&mut server);
    let _pointer = client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&client.queue.handle(), ());
    let window = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    server.place_window(&window.id, (700, 400).into());
    server.pointer_motion((710., 410.).into(), InputTime::now());
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::now());
    client.sync(&mut server);
    window.top._move(
        client.probe.seat.as_ref().unwrap(),
        client.probe.button_serial.unwrap(),
    );
    client.sync(&mut server);
    output(&mut server, (400, 250), 1.);
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        server.window(&window.id).unwrap().location(),
        Some((700, 400).into()),
        "output recovery must leave the active move grab in control"
    );
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    policy.recover_windows(&mut server);
    assert_eq!(
        server.window(&window.id).unwrap().location(),
        Some((300, 170).into())
    );

    server.pointer_motion((310., 180.).into(), InputTime::now());
    server.pointer_button(0x110, ButtonState::Pressed, InputTime::now());
    client.sync(&mut server);
    window.top.resize(
        client.probe.seat.as_ref().unwrap(),
        client.probe.button_serial.unwrap(),
        xdg_toplevel::ResizeEdge::TopLeft,
    );
    client.sync(&mut server);
    output(&mut server, (200, 150), 1.);
    policy.reconcile_windows(&mut server, true);
    server.pointer_button(0x110, ButtonState::Released, InputTime::now());
    client.sync(&mut server);
    policy.recover_windows(&mut server);
    assert_eq!(
        server.window(&window.id).unwrap().location(),
        Some((300, 170).into()),
        "the release alone does not complete the client's resize geometry"
    );
    client.commit(&mut server, &window.surface, (100, 80));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        server.window(&window.id).unwrap().location(),
        Some((100, 70).into())
    );

    server.place_window(&window.id, (500, 300).into());
    window.top.set_maximized();
    client.sync(&mut server);
    client.commit(&mut server, &window.surface, (200, 150));
    policy.reconcile_windows(&mut server, true);
    output(&mut server, (80, 60), 1.);
    policy.reconcile_windows(&mut server, true);
    client.sync(&mut server);
    client.commit(&mut server, &window.surface, (80, 60));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        server.window(&window.id).unwrap().mode(),
        WindowMode::Maximized
    );
    window.top.unset_maximized();
    client.sync(&mut server);
    client.commit(&mut server, &window.surface, (100, 80));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        server.window(&window.id).unwrap().location(),
        Some((0, 0).into()),
        "floating restore must not resurrect an off-output placement"
    );
    assert_eq!(
        server.window(&window.id).unwrap().geometry().unwrap().size,
        (100, 80).into()
    );
    let target = server.window(&window.id).unwrap().mapping().unwrap();
    let slot = Rectangle::new((30, 20).into(), (50, 40).into());
    server
        .arrange_windows(|_| {
            vec![WindowPlacement::Tiled {
                target,
                geometry: slot,
            }]
        })
        .unwrap();
    client.sync(&mut server);
    client.commit(&mut server, &window.surface, (50, 40));
    output(&mut server, (40, 30), 1.);
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        server.window(&window.id).unwrap().location(),
        Some(slot.loc),
        "floating recovery must not take ownership of a tile slot"
    );
    let target = server.window(&window.id).unwrap().mapping().unwrap();
    server
        .arrange_windows(|_| vec![WindowPlacement::RestoreFloating { target }])
        .unwrap();
    client.sync(&mut server);
    client.commit(&mut server, &window.surface, (100, 80));
    policy.reconcile_windows(&mut server, true);
    assert_eq!(
        server.window(&window.id).unwrap().location(),
        Some((0, 0).into())
    );
}

#[test]
fn reserved_override_restores_window_navigation_and_reenables_inhibition_on_user_request() {
    let mut server = WaylandServer::new().unwrap();
    let mut policy = DesktopPolicy::new(&mut server, interaction_settings()).unwrap();
    output(&mut server, (1000, 700), 1.);
    let mut client = Client::new(&mut server);
    let first = client.window(&mut server, (100, 80));
    let second = client.window(&mut server, (100, 80));
    policy.reconcile_windows(&mut server, true);
    server.set_keyboard_focus(Some(&second.id));
    let inhibitor = client.probe.shortcuts.as_ref().unwrap().inhibit_shortcuts(
        &second.surface,
        client.probe.seat.as_ref().unwrap(),
        &client.queue.handle(),
        (),
    );
    client.sync(&mut server);
    chord(&mut server, &mut policy, &[56, 64]);
    assert_eq!(server.keyboard_focus(), Some(&second.id));
    chord(&mut server, &mut policy, &[56, 42, 88]);
    client.sync(&mut server);
    assert_eq!(client.probe.inhibition, [true, false]);
    chord(&mut server, &mut policy, &[56, 64]);
    assert_eq!(
        server.keyboard_focus(),
        Some(&first.id),
        "the reserved binding must restore desktop keyboard navigation"
    );
    server.set_keyboard_focus(Some(&second.id));
    inhibitor.destroy();
    client.sync(&mut server);
    let _replacement = client.probe.shortcuts.as_ref().unwrap().inhibit_shortcuts(
        &second.surface,
        client.probe.seat.as_ref().unwrap(),
        &client.queue.handle(),
        (),
    );
    client.sync(&mut server);
    assert_eq!(client.probe.inhibition.last(), Some(&false));
    chord(&mut server, &mut policy, &[56, 42, 88]);
    client.sync(&mut server);
    assert_eq!(client.probe.inhibition.last(), Some(&true));
    chord(&mut server, &mut policy, &[56, 64]);
    assert_eq!(server.keyboard_focus(), Some(&second.id));
}

fn floating_settings() -> crate::config::Settings {
    let mut settings = crate::config::Settings::defaults();
    settings.layout.selected = crate::config::LayoutKind::Floating;
    settings
}
