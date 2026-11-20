use super::*;
use crate::{
    backend::GammaDevice,
    wayland::{OutputConfiguration, OutputDescription},
};
use smithay::{
    backend::drm::DrmDeviceFd,
    reexports::drm::control::{Device, crtc},
    utils::DeviceFd,
};
use std::{
    fs::{File, OpenOptions},
    io::Write,
    os::fd::OwnedFd,
};
use wayland_client::protocol::wl_output;
use wayland_protocols_wlr::gamma_control::v1::client::{
    zwlr_gamma_control_manager_v1 as manager, zwlr_gamma_control_v1 as control,
};

static DEVICE: Mutex<()> = Mutex::new(());

#[derive(Default)]
struct Globals {
    manager: Option<manager::ZwlrGammaControlManagerV1>,
    output: Option<wl_output::WlOutput>,
}
type SharedGlobals = Arc<Mutex<Globals>>;
#[derive(Default)]
struct Events {
    size: Option<u32>,
    failed: usize,
}
type Log = Arc<Mutex<Events>>;
impl Dispatch<wl_registry::WlRegistry, SharedGlobals> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        globals: &SharedGlobals,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            let mut globals = globals.lock().unwrap();
            match interface.as_str() {
                "zwlr_gamma_control_manager_v1" => {
                    assert_eq!(version, 1);
                    globals.manager = Some(registry.bind(name, 1, qh, ()));
                }
                "wl_output" => globals.output = Some(registry.bind(name, version.min(4), qh, ())),
                _ => (),
            }
        }
    }
}
delegate_noop!(Probe: manager::ZwlrGammaControlManagerV1);
impl Dispatch<control::ZwlrGammaControlV1, Log> for Probe {
    fn event(
        _: &mut Self,
        _: &control::ZwlrGammaControlV1,
        event: control::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut log = log.lock().unwrap();
        match event {
            control::Event::GammaSize { size } => log.size = Some(size),
            control::Event::Failed => log.failed += 1,
            _ => unreachable!(),
        }
    }
}
fn bind(client: &mut TestClient, server: &mut WaylandServer) -> SharedGlobals {
    let globals = SharedGlobals::default();
    client
        .connection
        .display()
        .get_registry(&client.queue.handle(), globals.clone());
    client.sync(server);
    globals
}
fn control(
    client: &mut TestClient,
    server: &mut WaylandServer,
    globals: &SharedGlobals,
) -> (control::ZwlrGammaControlV1, Log) {
    let log = Log::default();
    let globals = globals.lock().unwrap();
    let resource = globals.manager.as_ref().unwrap().get_gamma_control(
        globals.output.as_ref().unwrap(),
        &client.queue.handle(),
        log.clone(),
    );
    drop(globals);
    client.sync(server);
    (resource, log)
}
struct Driver {
    fd: DrmDeviceFd,
    crtc: crtc::Handle,
    original: Vec<u16>,
}
impl Driver {
    fn new() -> Self {
        let path = std::env::var_os("AFAR_GAMMA_TEST_DEVICE")
            .expect("set AFAR_GAMMA_TEST_DEVICE to an isolated, explicitly authorized KMS node");
        let fd = DrmDeviceFd::new_master(DeviceFd::from(OwnedFd::from(
            OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
                .unwrap(),
        )))
        .unwrap();
        let crtc = fd
            .resource_handles()
            .unwrap()
            .crtcs()
            .iter()
            .copied()
            .find(|crtc| fd.get_crtc(*crtc).unwrap().gamma_length() > 1)
            .expect("test device needs a hardware gamma table");
        let size = fd.get_crtc(crtc).unwrap().gamma_length() as usize;
        let mut driver = Self {
            fd,
            crtc,
            original: vec![0; size * 3],
        };
        driver.original = driver.table();
        driver
    }
    fn size(&self) -> usize {
        self.original.len() / 3
    }
    fn table(&self) -> Vec<u16> {
        let mut table = vec![0; self.size() * 3];
        let (red, rest) = table.split_at_mut(self.size());
        let (green, blue) = rest.split_at_mut(self.size());
        self.fd.get_gamma(self.crtc, red, green, blue).unwrap();
        table
    }
    fn curve(&self, divisor: u64) -> Vec<u16> {
        (0..3)
            .flat_map(|channel| {
                (0..self.size()).map(move |i| {
                    ((i as u64 * 65535) / (self.size() - 1) as u64 / (divisor + channel)) as u16
                })
            })
            .collect()
    }
    fn install(&self, server: &mut WaylandServer) {
        server
            .enable_gamma_control(GammaDevice::new(&self.fd, self.crtc).unwrap().unwrap())
            .unwrap();
    }
}
impl Drop for Driver {
    fn drop(&mut self) {
        let (red, rest) = self.original.split_at(self.size());
        let (green, blue) = rest.split_at(self.size());
        self.fd.set_gamma(self.crtc, red, green, blue).unwrap();
    }
}
fn file(table: &[u16]) -> File {
    let mut file = File::from(
        rustix::fs::memfd_create(c"afar-gamma-test", rustix::fs::MemfdFlags::CLOEXEC).unwrap(),
    );
    file.write_all(
        &table
            .iter()
            .flat_map(|value| value.to_ne_bytes())
            .collect::<Vec<_>>(),
    )
    .unwrap();
    file
}
fn published() -> WaylandServer {
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            transform: smithay::utils::Transform::Normal,
            size: (80, 60).into(),
            location: (0, 0).into(),
            scale: 1.,
            refresh_millihertz: 60_000,
        },
    );
    server
}
fn wait(driver: &Driver, server: &mut WaylandServer, client: &mut TestClient, table: &[u16]) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        client.sync(server);
        if driver.table() == table {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "gamma worker did not apply the requested table"
        );
        let mut fds = [PollFd::from_borrowed_fd(server.as_fd(), PollFlags::IN)];
        poll(
            &mut fds,
            Some(&Timespec {
                tv_sec: 0,
                tv_nsec: 20_000_000,
            }),
        )
        .unwrap();
    }
}

#[test]
fn nested_gamma_is_not_advertised_without_a_hardware_backend() {
    let mut server = published();
    let mut client = TestClient::connect(&mut server);
    let globals = bind(&mut client, &mut server);
    assert!(globals.lock().unwrap().manager.is_none());
    server.set_rendering_active(false);
    server.remove_output(&server.output_identity().unwrap());
    client.sync(&mut server);
    assert!(globals.lock().unwrap().manager.is_none());
}

#[test]
#[ignore = "requires AFAR_GAMMA_TEST_DEVICE; changes only an isolated or authorized CRTC gamma table"]
fn native_gamma_applies_exclusively_restores_and_survives_pause_and_parent_destruction() {
    let _guard = DEVICE.lock().unwrap();
    let driver = Driver::new();
    let mut server = published();
    let mut first = TestClient::connect(&mut server);
    let globals = bind(&mut first, &mut server);
    assert!(globals.lock().unwrap().manager.is_none());
    driver.install(&mut server);
    first.sync(&mut server);
    first.sync(&mut server);
    let (control, log) = control(&mut first, &mut server, &globals);
    assert_eq!(log.lock().unwrap().size, Some(driver.size() as u32));
    let mut second = TestClient::connect(&mut server);
    let others = bind(&mut second, &mut server);
    let (_blocked, blocked) = self::control(&mut second, &mut server, &others);
    assert_eq!(blocked.lock().unwrap().failed, 1);
    let warm = driver.curve(2);
    let table = file(&warm);
    control.set_gamma(table.as_fd());
    globals.lock().unwrap().manager.as_ref().unwrap().destroy();
    wait(&driver, &mut server, &mut first, &warm);
    server.set_rendering_active(false);
    assert_eq!(
        driver.table(),
        driver.original,
        "inactive session retained a client gamma table"
    );
    let warmer = driver.curve(3);
    let table = file(&warmer);
    control.set_gamma(table.as_fd());
    first.sync(&mut server);
    assert_eq!(
        driver.table(),
        driver.original,
        "paused session modified hardware"
    );
    server.set_rendering_active(true);
    wait(&driver, &mut server, &mut first, &warmer);
    server.set_input_active(false);
    assert_eq!(driver.table(), driver.original);
    server.set_input_active(true);
    wait(&driver, &mut server, &mut first, &warmer);
    control.destroy();
    first.sync(&mut server);
    assert_eq!(
        driver.table(),
        driver.original,
        "control destruction did not restore the original table"
    );
    let (replacement, replacement_log) = self::control(&mut second, &mut server, &others);
    assert_eq!(
        replacement_log.lock().unwrap().size,
        Some(driver.size() as u32)
    );
    replacement.set_gamma(file(&warm).as_fd());
    wait(&driver, &mut server, &mut second, &warm);
    second.disconnect(&mut server);
    assert_eq!(
        driver.table(),
        driver.original,
        "disconnect retained a client gamma table"
    );
    let mut last = TestClient::connect(&mut server);
    let globals = bind(&mut last, &mut server);
    let (last_control, last_log) = self::control(&mut last, &mut server, &globals);
    last_control.set_gamma(file(&warm).as_fd());
    wait(&driver, &mut server, &mut last, &warm);
    server.remove_output(&server.output_identity().unwrap());
    last.sync(&mut server);
    assert_eq!(last_log.lock().unwrap().failed, 1);
    assert_eq!(
        driver.table(),
        driver.original,
        "output removal retained a client gamma table"
    );
}

#[test]
#[ignore = "requires AFAR_GAMMA_TEST_DEVICE; actual DRM readback, malformed fd isolation and pending control retirement"]
fn native_gamma_rejects_malformed_fds_and_never_applies_a_retired_controllers_reply() {
    let _guard = DEVICE.lock().unwrap();
    let driver = Driver::new();
    let mut server = published();
    driver.install(&mut server);
    let mut client = TestClient::connect(&mut server);
    let globals = bind(&mut client, &mut server);
    let (old, _) = control(&mut client, &mut server, &globals);
    old.set_gamma(file(&driver.curve(2)).as_fd());
    old.destroy();
    let (new, _) = control(&mut client, &mut server, &globals);
    let warm = driver.curve(4);
    new.set_gamma(file(&warm).as_fd());
    wait(&driver, &mut server, &mut client, &warm);
    client.disconnect(&mut server);
    assert_eq!(driver.table(), driver.original);
    let mut healthy = TestClient::connect(&mut server);
    for pipe in [false, true] {
        let mut client = TestClient::connect(&mut server);
        let globals = bind(&mut client, &mut server);
        let (control, _) = control(&mut client, &mut server, &globals);
        let warm = driver.curve(2);
        control.set_gamma(file(&warm).as_fd());
        wait(&driver, &mut server, &mut client, &warm);
        let (fd, _writer) = if pipe {
            let (read, write) = rustix::pipe::pipe().unwrap();
            (read, Some(write))
        } else {
            (OwnedFd::from(file(&[1, 2])), None)
        };
        control.set_gamma(fd.as_fd());
        client.connection.flush().unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        let error = loop {
            server.dispatch().unwrap();
            healthy.sync(&mut server);
            let mut fds = [PollFd::from_borrowed_fd(
                client.socket.as_fd(),
                PollFlags::IN,
            )];
            if poll(
                &mut fds,
                Some(&Timespec {
                    tv_sec: 0,
                    tv_nsec: 20_000_000,
                }),
            )
            .unwrap()
                > 0
                && let Err(error) = client.queue.blocking_dispatch(&mut client.probe)
            {
                break error;
            }
            assert!(
                Instant::now() < deadline,
                "bad gamma fd stalled the compositor"
            );
        };
        assert!(matches!(error, wayland_client::DispatchError::Backend(_)));
        assert_eq!(
            client.connection.protocol_error().unwrap().code,
            control::Error::InvalidGamma as u32
        );
        healthy.sync(&mut server);
        assert_eq!(driver.table(), driver.original);
    }
}

#[test]
#[ignore = "requires AFAR_GAMMA_TEST_DEVICE; changes only an isolated or authorized CRTC gamma table"]
fn gamma_ownership_survives_focus_changes_and_removal_of_an_unrelated_output() {
    let _guard = DEVICE.lock().unwrap();
    let driver = Driver::new();
    let mut server = published();
    let owner = server.output_identity().unwrap();
    driver.install(&mut server);
    let mut client = TestClient::connect(&mut server);
    let globals = bind(&mut client, &mut server);
    let owner_resource = globals.lock().unwrap().output.clone().unwrap();
    let configuration = OutputConfiguration {
        location: (80, 0).into(),
        ..server.output_configuration().unwrap()
    };
    let other = server
        .install_output(
            OutputDescription {
                name: "DP-1".into(),
                ..OutputDescription::nested()
            },
            configuration,
            crate::wayland::output_scale::Scaling::new(configuration.scale),
            crate::wayland::output_power::OutputPower::new(false),
        )
        .downgrade();
    server.state.refresh_output_configuration();
    server.state.outputs.focus(&other);
    let log = Log::default();
    let control = globals
        .lock()
        .unwrap()
        .manager
        .as_ref()
        .unwrap()
        .get_gamma_control(&owner_resource, &client.queue.handle(), log.clone());
    client.sync(&mut server);
    assert_eq!(log.lock().unwrap().size, Some(driver.size() as u32));
    let warm = driver.curve(2);
    control.set_gamma(file(&warm).as_fd());
    wait(&driver, &mut server, &mut client, &warm);
    let changed = OutputConfiguration {
        scale: 2.,
        ..configuration
    };
    assert!(server.configure_output(&other, changed));
    assert!(server.replace_output(
        &other,
        OutputDescription {
            name: "DP-1".into(),
            ..OutputDescription::nested()
        },
        changed
    ));
    client.sync(&mut server);
    assert_eq!(log.lock().unwrap().failed, 0);
    assert_eq!(driver.table(), warm);
    let other = server
        .outputs()
        .find(|(output, _)| output.name() == "DP-1")
        .unwrap()
        .0
        .downgrade();
    assert!(server.remove_output(&other));
    client.sync(&mut server);
    assert_eq!(log.lock().unwrap().failed, 0);
    assert_eq!(driver.table(), warm);
    let warmer = driver.curve(3);
    control.set_gamma(file(&warmer).as_fd());
    wait(&driver, &mut server, &mut client, &warmer);
    assert!(server.remove_output(&owner));
    client.sync(&mut server);
    assert_eq!(log.lock().unwrap().failed, 1);
    assert_eq!(driver.table(), driver.original);
}
