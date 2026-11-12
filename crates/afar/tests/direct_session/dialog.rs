use super::*;
use wayland_protocols::xdg::dialog::v1::client::{xdg_dialog_v1, xdg_wm_dialog_v1};

delegate_noop!(Probe: xdg_dialog_v1::XdgDialogV1);
delegate_noop!(Probe: xdg_wm_dialog_v1::XdgWmDialogV1);

pub(super) fn run(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    qh: &QueueHandle<Probe>,
    parent: (&wl_surface::WlSurface, &xdg_toplevel::XdgToplevel),
    other: &wl_surface::WlSurface,
) {
    let keys = state.keys.len();
    let releases = state.key_releases.len();
    marker("TRANSIENT_PLACE_PARENT");
    until(connection, queue, state, |state| {
        state.focus == Some(parent.0.id().protocol_id())
            && state.key_releases[releases..].contains(&(parent.0.id().protocol_id(), 56))
    });
    let surface = state.compositor.as_ref().unwrap().create_surface(qh, ());
    let id = surface.id().protocol_id();
    let xdg = state
        .xdg
        .as_ref()
        .unwrap()
        .get_xdg_surface(&surface, qh, id);
    let top = xdg.get_toplevel(qh, ());
    top.set_parent(Some(parent.1));
    let hint = state.dialogs.as_ref().unwrap().get_xdg_dialog(&top, qh, ());
    hint.set_modal();
    surface.commit();
    until(connection, queue, state, |state| {
        state.configured.contains(&id)
    });
    let mut file = File::from(memfd_create("native-modal", MemfdFlags::CLOEXEC).unwrap());
    file.write_all(&[0x44; 64 * 32 * 4]).unwrap();
    let pool = state
        .shm
        .as_ref()
        .unwrap()
        .create_pool(file.as_fd(), 64 * 32 * 4, qh, ());
    let buffer = pool.create_buffer(0, 64, 32, 256, wl_shm::Format::Xrgb8888, qh, ());
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, 64, 32);
    state
        .presentation
        .as_ref()
        .unwrap()
        .feedback(&surface, qh, 0xfffe_0000);
    surface.commit();
    until(connection, queue, state, |state| {
        state.focus == Some(id) && state.presented.contains_key(&0xfffe_0000)
    });
    marker("MODAL_OTHER");
    until(connection, queue, state, |state| {
        state.focus == Some(other.id().protocol_id())
            && state.key_releases[releases..].contains(&(other.id().protocol_id(), 56))
    });
    marker("MODAL_FOCUS_KEY");
    until(connection, queue, state, |state| {
        state.focus == Some(id) && state.key_releases[releases..].contains(&(id, 48))
    });
    assert!(state.keys[keys..].contains(&(id, 48)));
    assert!(
        !state.keys[keys..].contains(&(parent.0.id().protocol_id(), 48)),
        "a parent activation sent the modal dialog's key to its parent"
    );
    // Toolkits may destroy the hint before unmapping the transient window.
    hint.destroy();
    surface.attach(None, 0, 0);
    surface.commit();
    until(connection, queue, state, |state| {
        state.focus == Some(parent.0.id().protocol_id())
    });
    marker("MODAL_PARENT_KEY");
    until(connection, queue, state, |state| {
        state.key_releases[releases..].contains(&(parent.0.id().protocol_id(), 46))
    });
    top.destroy();
    xdg.destroy();
    surface.destroy();
    buffer.destroy();
    pool.destroy();
    queue.roundtrip(state).unwrap();
    let restored = state.key_releases.len();
    marker("TRANSIENT_RESTORE_PARENT");
    until(connection, queue, state, |state| {
        state.key_releases[restored..].contains(&(parent.0.id().protocol_id(), 56))
    });
    let released = state.key_releases.len();
    marker("MODAL_RETURN");
    until(connection, queue, state, |state| {
        state.focus == Some(other.id().protocol_id())
            && state.key_releases[released..].contains(&(other.id().protocol_id(), 56))
    });
    state.keys.truncate(keys);
    state.key_releases.truncate(releases);
    println!(
        "native session: a dialog centers on its moved parent, spatial focus reaches its neighbor and cycling restores parent input after unmap"
    );
}
