use super::*;

pub(super) fn run() {
    use smithay::reexports::drm::Device as _;
    #[derive(Debug)]
    struct Card(File);
    impl AsFd for Card {
        fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
            self.0.as_fd()
        }
    }
    impl smithay::reexports::drm::Device for Card {}
    let card = Card(
        OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/dri/card0")
            .unwrap(),
    );
    assert_eq!(
        card.get_driver().unwrap().name(),
        "vkms",
        "this case owns only the isolated VKMS device"
    );
    drop(card);
    let directory = tempfile::tempdir().unwrap();
    let seat_socket = directory.path().join("seat.sock");
    let wayland_socket = directory.path().join("wayland.sock");
    let control_socket = directory.path().join("control.sock");
    let log = directory.path().join("afar.log");
    let config = directory.path().join("config.kdl");
    std::fs::write(&config, "autostart #false\nlayout { default \"floating\"; }\n").unwrap();
    let listener = UnixListener::bind(&seat_socket).unwrap();
    let broker = thread::spawn(move || broker(listener, Arc::new(AtomicUsize::new(0))));
    let mut child = ChildGuard(
        Command::new(std::env::var_os("AFAR_NATIVE_BINARY").unwrap())
            .args([
                "--drm-device",
                "/dev/dri/card0",
                "--connector",
                "Virtual-1",
                "--socket",
            ])
            .arg(&wayland_socket)
            .arg("--control-socket")
            .arg(&control_socket)
            .arg("--config")
            .arg(&config)
            .env("LIBSEAT_BACKEND", "seatd")
            .env("SEATD_SOCK", &seat_socket)
            .env("RUST_LOG", "warn,afar=info,afar_core=info")
            .stdin(Stdio::null())
            .stderr(Stdio::from(File::create(&log).unwrap()))
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while !wayland_socket.exists() {
        assert!(
            Instant::now() < deadline && child.0.try_wait().unwrap().is_none(),
            "native startup failed: {}",
            std::fs::read_to_string(&log).unwrap()
        );
        thread::sleep(Duration::from_millis(10));
    }
    let connection =
        Connection::from_socket(UnixStream::connect(&wayland_socket).unwrap()).unwrap();
    let mut queue = connection.new_event_queue();
    let qh = queue.handle();
    connection.display().get_registry(&qh, ());
    let mut state = Probe {
        diagnostic: Some(log.clone()),
        compositor_pid: Some(child.0.id()),
        ..Default::default()
    };
    until(&connection, &mut queue, &mut state, |state| {
        state.output_mode.is_some() && state.presentation.is_some()
    });
    let surface = state.compositor.as_ref().unwrap().create_surface(&qh, ());
    let id = surface.id().protocol_id();
    let xdg = state
        .xdg
        .as_ref()
        .unwrap()
        .get_xdg_surface(&surface, &qh, id);
    let top = xdg.get_toplevel(&qh, ());
    surface.commit();
    until(&connection, &mut queue, &mut state, |state| {
        state.configured.contains(&id)
    });
    let mut file =
        File::from(memfd_create("afar-output-owner-client", MemfdFlags::CLOEXEC).unwrap());
    file.write_all(&[0x33; 64 * 64 * 4]).unwrap();
    let pool = state
        .shm
        .as_ref()
        .unwrap()
        .create_pool(file.as_fd(), 64 * 64 * 4, &qh, ());
    let buffer = pool.create_buffer(0, 64, 64, 256, wl_shm::Format::Xrgb8888, &qh, ());
    for round in 0..4 {
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, 64, 64);
        surface.frame(&qh, ());
        state
            .presentation
            .as_ref()
            .unwrap()
            .feedback(&surface, &qh, round);
        surface.commit();
        until(&connection, &mut queue, &mut state, |state| {
            state.presented.contains_key(&round)
        });
        let generation = state.output_generation;
        // Queue fresh client work immediately before retiring the published head.
        surface.damage_buffer(0, 0, 64, 64);
        surface.frame(&qh, ());
        surface.commit();
        connection.flush().unwrap();
        std::fs::write("/config/vkms/test/connectors/o0/status", b"2\n").unwrap();
        until(&connection, &mut queue, &mut state, |state| {
            state.output_global.is_none()
        });
        let frames = state.frames;
        surface.frame(&qh, ());
        surface.commit();
        queue.roundtrip(&mut state).unwrap();
        assert_eq!(
            state.frames, frames,
            "headless output delivered a presentation callback"
        );
        std::fs::write("/config/vkms/test/connectors/o0/status", b"1\n").unwrap();
        until(&connection, &mut queue, &mut state, |state| {
            state.output_generation > generation && state.frames > frames
        });
    }
    top.destroy();
    xdg.destroy();
    surface.destroy();
    queue.roundtrip(&mut state).unwrap();
    rustix::process::kill_process(
        rustix::process::Pid::from_raw(child.0.id() as i32).unwrap(),
        rustix::process::Signal::TERM,
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            assert!(
                status.success(),
                "native cleanup failed: {}",
                std::fs::read_to_string(&log).unwrap()
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "native cleanup did not finish: {}",
            std::fs::read_to_string(&log).unwrap()
        );
        thread::sleep(Duration::from_millis(10));
    }
    broker.join().unwrap();
    assert!(!wayland_socket.exists() && !control_socket.exists());
    println!(
        "PASS: native output owners present SHM content, survive four connector retirements and return without restarting clients, and release all seat leases on shutdown"
    );
}
