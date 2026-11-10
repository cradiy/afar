use super::*;
use wayland_protocols::ext::session_lock::v1::client::{
    ext_session_lock_manager_v1 as manager, ext_session_lock_surface_v1 as role,
    ext_session_lock_v1 as lock,
};
use wayland_protocols_wlr::output_power_management::v1::client::zwlr_output_power_v1 as power;

#[derive(Default)]
pub(super) struct LockState {
    pub manager: Option<manager::ExtSessionLockManagerV1>,
    pub output: Option<wl_output::WlOutput>,
    locked: bool,
    next_feedback: u32,
    configure: Option<(u32, u32, u32)>,
}
delegate_noop!(Probe: manager::ExtSessionLockManagerV1);
impl Dispatch<lock::ExtSessionLockV1, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &lock::ExtSessionLockV1,
        event: lock::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            lock::Event::Locked => state.lock_test.locked = true,
            lock::Event::Finished => panic!("native backend rejected its session lock"),
            _ => unreachable!(),
        }
    }
}
impl Dispatch<role::ExtSessionLockSurfaceV1, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &role::ExtSessionLockSurfaceV1,
        event: role::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let role::Event::Configure {
            serial,
            width,
            height,
        } = event
        {
            state.lock_test.configure = Some((serial, width, height));
        }
    }
}
pub(super) struct Locked {
    lock: lock::ExtSessionLockV1,
    pub surface: wl_surface::WlSurface,
    role: role::ExtSessionLockSurfaceV1,
    buffer: wl_buffer::WlBuffer,
    pool: wl_shm_pool::WlShmPool,
    _file: File,
}
impl Locked {
    pub fn finish(self, connection: &Connection, queue: &mut EventQueue<Probe>, state: &mut Probe) {
        self.lock.unlock_and_destroy();
        until(connection, queue, state, |state| {
            state
                .focus
                .is_some_and(|focus| focus != self.surface.id().protocol_id())
        });
        self.role.destroy();
        self.surface.destroy();
        self.buffer.destroy();
        self.pool.destroy();
        queue
            .roundtrip(state)
            .unwrap_or_else(|error| client_failed(state, error));
    }
}
pub(super) fn request(state: &mut Probe, qh: &QueueHandle<Probe>) -> lock::ExtSessionLockV1 {
    state.lock_test.locked = false;
    state.lock_test.configure = None;
    state.lock_test.manager.as_ref().unwrap().lock(qh, ())
}

pub(super) fn map(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    qh: &QueueHandle<Probe>,
    lock: lock::ExtSessionLockV1,
    restore: Option<&power::ZwlrOutputPowerV1>,
) -> Locked {
    let surface = state.compositor.as_ref().unwrap().create_surface(qh, ());
    let role = lock.get_lock_surface(&surface, state.lock_test.output.as_ref().unwrap(), qh, ());
    until(connection, queue, state, |state| {
        state.lock_test.configure.is_some() && state.lock_test.locked
    });
    if let Some(power) = restore {
        super::output_power::assert_dark();
        power.set_mode(power::Mode::On);
    }
    let (serial, width, height) = state.lock_test.configure.unwrap();
    role.ack_configure(serial);
    let bytes: Vec<_> = std::iter::repeat_n(0xff00ff00u32.to_ne_bytes(), (width * height) as usize)
        .flatten()
        .collect();
    let mut file = File::from(memfd_create("native-lock", MemfdFlags::CLOEXEC).unwrap());
    file.write_all(&bytes).unwrap();
    let pool = state
        .shm
        .as_ref()
        .unwrap()
        .create_pool(file.as_fd(), bytes.len() as i32, qh, ());
    let buffer = pool.create_buffer(
        0,
        width as i32,
        height as i32,
        width as i32 * 4,
        wl_shm::Format::Xrgb8888,
        qh,
        (),
    );
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, width as i32, height as i32);
    let previous = state.frames;
    surface.frame(qh, ());
    let id = surface.id().protocol_id();
    let feedback = 10_000 + state.lock_test.next_feedback;
    state.lock_test.next_feedback += 1;
    state
        .presentation
        .as_ref()
        .unwrap()
        .feedback(&surface, qh, feedback);
    surface.commit();
    until(connection, queue, state, |state| {
        state.frames > previous
            && state.focus == Some(id)
            && state.presented.contains_key(&feedback)
    });
    Locked {
        lock,
        surface,
        role,
        buffer,
        pool,
        _file: file,
    }
}

pub(super) fn run(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    qh: &QueueHandle<Probe>,
    restore: Option<&power::ZwlrOutputPowerV1>,
) -> Locked {
    queue.roundtrip(state).unwrap();
    let lock = request(state, qh);
    let locked = map(connection, queue, state, qh, lock, restore);
    control::locked();
    let id = locked.surface.id().protocol_id();
    let keys = state.keys.len();
    marker(if restore.is_some() {
        "DARK_LOCK_KEYS"
    } else {
        "SESSION_LOCK_KEYS"
    });
    until(connection, queue, state, |state| {
        state.keys[keys..].contains(&(id, 30))
    });
    assert_eq!(
        state.focus,
        Some(id),
        "desktop focus shortcuts escaped the lock"
    );
    println!(
        "native session: lock confirmation, protected presentation and exclusive physical keyboard input passed"
    );
    locked
}

pub(super) fn confirmed(state: &Probe) -> bool {
    state.lock_test.locked
}
