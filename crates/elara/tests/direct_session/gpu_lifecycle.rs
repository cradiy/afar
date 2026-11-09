use super::*;

pub(super) fn stress(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    qh: &QueueHandle<Probe>,
    surface: &wl_surface::WlSurface,
    buffer: &wl_buffer::WlBuffer,
    socket: &std::path::Path,
) {
    let mut gpu = gpu_buffer::Client::new(socket, state.diagnostic.clone());
    let mut sync = gpu
        .explicit_sync(&std::path::Path::new("/dev/dri").join(primary_node().file_name().unwrap()));
    let blocked_frames = gpu.block_acquire(&sync);
    queue.roundtrip(state).unwrap();
    marker("GPU_STRESS_FOCUS");
    until(connection, queue, state, |state| {
        state.focus == Some(surface.id().protocol_id())
    });
    for round in 0..32 {
        let node = primary_node();
        let _old_fd =
            File::open(std::path::Path::new("/dev/dri").join(node.file_name().unwrap())).unwrap();
        let generation = state.output_generation;
        let deadline = Instant::now() + Duration::from_secs(5);
        let (descriptor, fence) = loop {
            if Instant::now() >= deadline {
                client_failed(
                    state,
                    "GPU removal stress did not observe an unfinished registered frame",
                );
            }
            surface.attach(Some(buffer), 0, 0);
            surface.frame(qh, ());
            surface.damage_buffer(0, 0, 64, 64);
            surface.commit();
            connection.flush().unwrap();
            if let Some(pending) =
                diagnostics::pending_frame_fence(state.compositor_pid.unwrap()).unwrap()
            {
                break pending;
            }
            queue.roundtrip(state).unwrap();
        };
        println!("native GPU stress: removing round {round} with unfinished frame fd {descriptor}");
        std::fs::write(node.join("device/remove"), b"1\n").unwrap();
        let mut ready = [PollFd::new(&fence, PollFlags::IN)];
        poll(&mut ready, Some(&Timespec::default())).unwrap();
        println!(
            "native GPU stress: removed frame fd {descriptor}: readiness={:?}, result={:?}",
            ready[0].revents(),
            smithay::backend::renderer::sync::sync_file_result(fence.as_fd())
        );
        until(connection, queue, state, |state| {
            state.output_global.is_none()
        });
        queue
            .roundtrip(state)
            .unwrap_or_else(|error| client_failed(state, error));
        if round == 1 {
            sync.destroy_protocol_timelines();
            gpu.unmap_headless();
        }
        let frames = state.frames;
        let tag = 80_000 + round;
        surface.frame(qh, ());
        state
            .presentation
            .as_ref()
            .unwrap()
            .feedback(surface, qh, tag);
        surface.commit();
        queue
            .roundtrip(state)
            .unwrap_or_else(|error| client_failed(state, error));
        assert_eq!(state.frames, frames);
        assert!(!state.presented.contains_key(&tag));
        std::fs::write("/sys/bus/pci/rescan", b"1\n").unwrap();
        until(connection, queue, state, |state| {
            state.output_generation > generation
                && state.output_mode.is_some()
                && state.presented.contains_key(&tag)
                && state.frames > frames
        });
        let node = std::path::Path::new("/dev/dri").join(primary_node().file_name().unwrap());
        if round == 0 {
            gpu.resume_acquire(&mut sync, &node, blocked_frames);
        } else if round == 1 {
            sync.rebind(&node);
            until(connection, queue, state, |_| sync.released() == 1);
        }
        println!("native GPU stress: round {round} restored output and presented retained content");
    }
}

pub(super) fn run(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    qh: &QueueHandle<Probe>,
    surface: &wl_surface::WlSurface,
    pid: u32,
    socket: &std::path::Path,
) {
    connector_lock(connection, queue, state, qh, surface, pid);
    let mut gpu = gpu_buffer::Client::new(socket, state.diagnostic.clone());
    queue.roundtrip(state).unwrap();
    marker("GPU_BUFFER_RESTORE_FOCUS");
    until(connection, queue, state, |state| {
        state.focus == Some(surface.id().protocol_id())
    });
    let clock = state.presentation_clock;
    let protocol_globals: HashMap<_, _> = state
        .globals
        .iter()
        .filter(|(_, name)| {
            matches!(
                name.as_str(),
                "zwp_linux_dmabuf_v1" | "wp_linux_drm_syncobj_manager_v1"
            )
        })
        .map(|(id, name)| (*id, name.clone()))
        .collect();
    let mut retained_sync = None;
    for round in 0..2 {
        let old_output = state.output_generation;
        let old_node = primary_node();
        let mut blocked = (round == 1).then(|| {
            let sync = gpu.explicit_sync(
                &std::path::Path::new("/dev/dri").join(old_node.file_name().unwrap()),
            );
            let frames = gpu.block_acquire(&sync);
            (sync, frames)
        });
        // Keep the old file open across rescan so recovery cannot depend on
        // recycling the original card number. Queue rendering before removal.
        let _old_fd =
            File::open(std::path::Path::new("/dev/dri").join(old_node.file_name().unwrap()))
                .unwrap();
        surface.frame(qh, ());
        surface.damage_buffer(0, 0, 64, 64);
        surface.commit();
        connection.flush().unwrap();
        marker("REMOVE_GPU");
        std::fs::write(old_node.join("device/remove"), b"1\n").unwrap();
        until(connection, queue, state, |state| {
            state.output_global.is_none()
        });
        assert!(
            protocol_globals
                .iter()
                .all(|(id, name)| state.globals.get(id) == Some(name)),
            "backend outage replaced a server protocol global"
        );
        queue
            .roundtrip(state)
            .unwrap_or_else(|error| client_failed(state, error));
        assert!(
            state.focus.is_none(),
            "headless device retained keyboard focus"
        );
        let frames = state.frames;
        let feedback = 9000 + round;
        surface.frame(qh, ());
        state
            .presentation
            .as_ref()
            .unwrap()
            .feedback(surface, qh, feedback);
        surface.damage_buffer(0, 0, 64, 64);
        surface.commit();
        queue
            .roundtrip(state)
            .unwrap_or_else(|error| client_failed(state, error));
        assert_eq!(state.frames, frames, "headless output completed a frame");
        assert!(!state.presented.contains_key(&feedback));
        let lock = (round == 0).then(|| session_lock::request(state, qh));
        if lock.is_some() {
            queue
                .roundtrip(state)
                .unwrap_or_else(|error| client_failed(state, error));
            until(connection, queue, state, session_lock::confirmed);
            assert!(state.focus.is_none());
            println!("native session: headless locking confirmed without waiting for GPU return");
        }
        std::fs::write("/sys/bus/pci/rescan", b"1\n").unwrap();
        until(connection, queue, state, |state| {
            state.output_global.is_some()
                && state.output_generation > old_output
                && state.output_mode.is_some()
                && state
                    .globals
                    .values()
                    .any(|name| name == "zwp_linux_dmabuf_v1")
        });
        let locked = lock.map(|lock| {
            until(connection, queue, state, session_lock::confirmed);
            assert!(state.focus.is_none());
            assert!(
                !state.presented.contains_key(&feedback),
                "desktop content was presented while locking"
            );
            session_lock::map(connection, queue, state, qh, lock, None)
        });
        until(connection, queue, state, |state| state.focus.is_some());
        let before = state.keys.len();
        let target = state.focus.unwrap();
        marker(if round == 0 {
            "GPU_RETURN_KEY_0"
        } else {
            "GPU_RETURN_KEY_1"
        });
        until(connection, queue, state, |state| {
            state.keys[before..].contains(&(target, 44))
        });
        if let Some(locked) = locked {
            assert!(
                !state.presented.contains_key(&feedback),
                "desktop content was presented before unlock"
            );
            locked.finish(connection, queue, state);
        }
        until(connection, queue, state, |state| {
            state.frames > frames && state.presented.contains_key(&feedback)
        });
        assert_eq!(state.presentation_clock, clock);
        assert_eq!(state.presentation_outputs[&feedback].len(), 1);
        assert!(
            state.presented[&feedback]
                .3
                .contains(wp_presentation_feedback::Kind::HwCompletion)
        );
        let new_node = std::path::Path::new("/dev/dri").join(primary_node().file_name().unwrap());
        if let Some((sync, frames)) = &mut blocked {
            gpu.resume_acquire(sync, &new_node, *frames);
        } else {
            gpu.unavailable(9501 + round);
        }
        marker(if round == 0 {
            "GPU_BUFFER_FOCUS_0"
        } else {
            "GPU_BUFFER_FOCUS_1"
        });
        gpu.recover(
            &new_node,
            9600 + round,
            blocked.as_ref().map(|(sync, _)| sync),
        );
        queue.roundtrip(state).unwrap();
        marker(if round == 0 {
            "GPU_BUFFER_RESTORE_FOCUS_0"
        } else {
            "GPU_BUFFER_RESTORE_FOCUS_1"
        });
        until(connection, queue, state, |state| {
            state.focus == Some(surface.id().protocol_id())
        });
        println!(
            "native session: GPU removal/return round {round} {} -> {} retained clients, restored input and presented pending content",
            old_node.display(),
            primary_node().display()
        );
        if let Some((sync, _)) = blocked {
            retained_sync = Some(sync);
        }
    }
    let mut sync = retained_sync.unwrap();
    let (pending, mut unused_sync) = gpu.pending_release(
        &std::path::Path::new("/dev/dri").join(primary_node().file_name().unwrap()),
    );
    assert!(sync.server_timeline_fds(pid) > 0);
    sync.destroy_protocol_timelines();
    surface.frame(qh, ());
    surface.damage_buffer(0, 0, 64, 64);
    surface.commit();
    connection.flush().unwrap();
    std::fs::write(primary_node().join("device/remove"), b"1\n").unwrap();
    until(connection, queue, state, |state| {
        state.output_global.is_none()
    });
    queue
        .roundtrip(state)
        .unwrap_or_else(|error| client_failed(state, error));
    pending.destroy();
    gpu.unmap_headless();
    let generation = state.output_generation;
    state
        .presentation
        .as_ref()
        .unwrap()
        .feedback(surface, qh, 9900);
    surface.commit();
    queue.roundtrip(state).unwrap();
    assert!(!state.presented.contains_key(&9900));
    std::fs::write("/sys/bus/pci/rescan", b"1\n").unwrap();
    until(connection, queue, state, |state| {
        state.output_generation > generation
            && state.output_mode.is_some()
            && state.presented.contains_key(&9900)
    });
    sync.rebind(&std::path::Path::new("/dev/dri").join(primary_node().file_name().unwrap()));
    until(connection, queue, state, |_| sync.released() == 2);
    unused_sync.rebind(&std::path::Path::new("/dev/dri").join(primary_node().file_name().unwrap()));
    until(connection, queue, state, |_| unused_sync.released() == 1);
    assert_eq!(
        sync.server_timeline_fds(pid),
        0,
        "completed deferred releases retained timeline fds"
    );
    println!(
        "native session: headless unmap and unused submission cancellation preserve release after timeline object destruction; GPU return signals both and retires their exported fds"
    );
    std::fs::write(primary_node().join("device/remove"), b"1\n").unwrap();
    until(connection, queue, state, |state| {
        state.output_global.is_none()
    });
    queue
        .roundtrip(state)
        .unwrap_or_else(|error| client_failed(state, error));
    println!("native session: final GPU removal leaves a responsive headless session for shutdown");
}

fn primary_node() -> std::path::PathBuf {
    std::fs::read_dir("/sys/class/drm")
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .strip_prefix("card")
                .is_some_and(|index| !index.is_empty() && index.bytes().all(|b| b.is_ascii_digit()))
        })
        .unwrap()
}

fn connector_lock(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    qh: &QueueHandle<Probe>,
    surface: &wl_surface::WlSurface,
    pid: u32,
) {
    let prefix = format!("{}-", primary_node().file_name().unwrap().to_str().unwrap());
    let status = std::fs::read_dir("/sys/class/drm")
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with(&prefix)
        })
        .unwrap()
        .join("status");
    std::fs::write(&status, b"off\n").unwrap();
    // The sysfs override reprobes without a hotplug notification. Deliver the
    // changed card through the same kernel/udev path as a connector event.
    std::fs::write(primary_node().join("uevent"), b"change\n").unwrap();
    until(connection, queue, state, |state| {
        state.output_global.is_none()
    });
    let (mut touchscreen, touch) = touch::headless_devices(connection, queue, state, qh, pid);
    let lock = session_lock::request(state, qh);
    until(connection, queue, state, session_lock::confirmed);
    output_power::assert_dark();
    assert!(state.focus.is_none());
    let feedback = 9010;
    state
        .presentation
        .as_ref()
        .unwrap()
        .feedback(surface, qh, feedback);
    surface.frame(qh, ());
    surface.commit();
    queue
        .roundtrip(state)
        .unwrap_or_else(|error| client_failed(state, error));
    assert!(!state.presented.contains_key(&feedback));
    std::fs::write(&status, b"detect\n").unwrap();
    std::fs::write(primary_node().join("uevent"), b"change\n").unwrap();
    until(connection, queue, state, |state| {
        state.output_mode.is_some()
    });
    assert!(state.focus.is_none());
    let locked = session_lock::map(connection, queue, state, qh, lock, None);
    let target = locked.surface.id().protocol_id();
    let before = state.keys.len();
    marker("CONNECTOR_LOCK_KEYS");
    until(connection, queue, state, |state| {
        state.keys[before..].contains(&(target, 44))
    });
    touchscreen.send(b'D');
    until(connection, queue, state, |state| {
        state.touch.active.len() == 1
            && state
                .touch
                .active
                .values()
                .all(|surface| *surface == target)
    });
    let device = touchscreen.device;
    drop(touchscreen);
    until(connection, queue, state, |state| {
        !touch::available(state) && state.touch.active.is_empty() && !gestures::open_by(pid, device)
    });
    assert_eq!(state.focus, Some(target));
    touch.release();
    queue.roundtrip(state).unwrap();
    println!(
        "native session: headless touch hotplug retains the surviving device, restores lock-surface input and retires final contacts, capabilities and leases"
    );
    assert!(!state.presented.contains_key(&feedback));
    locked.finish(connection, queue, state);
    until(connection, queue, state, |state| {
        state.presented.contains_key(&feedback)
    });
    println!(
        "native session: connector loss clears real KMS scanout, confirms headless locking and restores protected input before desktop presentation"
    );
}
