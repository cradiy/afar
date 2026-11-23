use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fs::{MemfdFlags, memfd_create},
    net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, sendmsg},
};
use smithay::input::keyboard::xkb;
use std::{
    collections::HashMap,
    fs::{File, OpenOptions},
    io::{IoSlice, Read, Write},
    mem::MaybeUninit,
    os::{
        fd::AsFd,
        unix::{
            fs::FileExt,
            net::{UnixListener, UnixStream},
        },
    },
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop,
    protocol::{
        wl_buffer, wl_callback, wl_compositor, wl_keyboard, wl_output, wl_pointer, wl_registry,
        wl_seat, wl_shm, wl_shm_pool, wl_subcompositor, wl_subsurface, wl_surface,
    },
};
use wayland_protocols::{
    wp::cursor_shape::v1::client::{wp_cursor_shape_device_v1, wp_cursor_shape_manager_v1},
    wp::presentation_time::client::{wp_presentation, wp_presentation_feedback},
    wp::relative_pointer::zv1::client::{zwp_relative_pointer_manager_v1, zwp_relative_pointer_v1},
    xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
};

use wayland_protocols::xdg::activation::v1::client::{xdg_activation_token_v1, xdg_activation_v1};

#[path = "direct_session/alpha_modifier.rs"]
mod alpha_modifier;
#[path = "direct_session/capture.rs"]
mod capture;
#[path = "direct_session/configuration.rs"]
mod configuration;
#[path = "direct_session/control.rs"]
mod control;
#[path = "direct_session/diagnostics.rs"]
mod diagnostics;
#[path = "direct_session/dialog.rs"]
mod dialog;
#[path = "direct_session/dnd.rs"]
mod dnd;
#[path = "direct_session/fifo.rs"]
mod fifo;
#[path = "direct_session/gestures.rs"]
mod gestures;
#[path = "direct_session/gpu_buffer.rs"]
mod gpu_buffer;
#[path = "direct_session/gpu_lifecycle.rs"]
mod gpu_lifecycle;
#[path = "direct_session/gpu_sync.rs"]
mod gpu_sync;
#[path = "direct_session/idle.rs"]
mod idle;
#[path = "direct_session/keyboard_layout.rs"]
mod keyboard_layout;
#[path = "direct_session/keyboard_operation.rs"]
mod keyboard_operation;
#[path = "direct_session/keyboard_repeat.rs"]
mod keyboard_repeat;
#[path = "direct_session/layer.rs"]
mod layer;
#[path = "direct_session/layout.rs"]
mod layout;
#[path = "direct_session/maximized_move.rs"]
mod maximized_move;
#[path = "direct_session/multi_output.rs"]
mod multi_output;
#[path = "direct_session/native_client.rs"]
mod native_client;
#[path = "direct_session/navigation.rs"]
mod navigation;
#[path = "direct_session/output_owners.rs"]
mod output_owners;
#[path = "direct_session/output_power.rs"]
mod output_power;
#[path = "direct_session/owner_pointer.rs"]
mod owner_pointer;
#[path = "direct_session/pointer_capture.rs"]
mod pointer_capture;
#[path = "direct_session/scrolling.rs"]
mod scrolling;
#[path = "direct_session/session_lock.rs"]
mod session_lock;
#[path = "direct_session/subscriptions.rs"]
mod subscriptions;
#[path = "direct_session/top_edge.rs"]
mod top_edge;
#[path = "direct_session/touch.rs"]
mod touch;

const SERVER: u16 = 1 << 15;
struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn send(socket: &mut UnixStream, opcode: u16, body: &[u8]) {
    socket.write_all(&opcode.to_ne_bytes()).unwrap();
    socket
        .write_all(&(body.len() as u16).to_ne_bytes())
        .unwrap();
    socket.write_all(body).unwrap();
}
fn broker(listener: UnixListener, resumed: Arc<AtomicUsize>) {
    let (mut socket, _) = listener.accept().unwrap();
    let timeout = if std::env::var("AFAR_NATIVE_REVIEW").as_deref() == Ok("1") {
        None
    } else {
        Some(Duration::from_secs(60))
    };
    socket.set_read_timeout(timeout).unwrap();
    let mut leases = HashMap::new();
    let mut next_id = 1i32;
    let mut disabling = false;
    loop {
        let mut header = [0; 4];
        socket.read_exact(&mut header).unwrap();
        let opcode = u16::from_ne_bytes([header[0], header[1]]);
        let mut body = vec![0; u16::from_ne_bytes([header[2], header[3]]) as usize];
        socket.read_exact(&mut body).unwrap();
        match opcode {
            1 => {
                let name = b"seat0\0";
                let mut body = Vec::from((name.len() as u16).to_ne_bytes());
                body.extend_from_slice(name);
                send(&mut socket, SERVER | 1, &body);
                send(&mut socket, SERVER | 6, &[]);
            }
            3 => {
                let path = std::str::from_utf8(&body[2..body.len() - 1]).unwrap();
                assert!(path.starts_with("/dev/dri/card") || path.starts_with("/dev/input/event"));
                let file = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(path)
                    .unwrap();
                let id = next_id;
                next_id += 1;
                let mut packet = Vec::from((SERVER | 3).to_ne_bytes());
                packet.extend_from_slice(&4u16.to_ne_bytes());
                packet.extend_from_slice(&id.to_ne_bytes());
                let fds = [file.as_fd()];
                let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
                let mut ancillary = SendAncillaryBuffer::new(&mut space);
                assert!(ancillary.push(SendAncillaryMessage::ScmRights(&fds)));
                assert_eq!(
                    sendmsg(
                        &socket,
                        &[IoSlice::new(&packet)],
                        &mut ancillary,
                        SendFlags::empty()
                    )
                    .unwrap(),
                    packet.len()
                );
                leases.insert(id, (path.to_owned(), file));
            }
            4 => {
                let id = i32::from_ne_bytes(body.try_into().unwrap());
                assert!(leases.remove(&id).is_some());
                send(&mut socket, SERVER | 4, &[]);
            }
            6 => {
                assert_eq!(i32::from_ne_bytes(body.try_into().unwrap()), 1);
                send(&mut socket, SERVER | 8, &[]);
                send(&mut socket, SERVER | 5, &[]);
                disabling = true;
            }
            5 => {
                assert!(disabling);
                assert!(
                    leases
                        .values()
                        .all(|(path, _)| !path.starts_with("/dev/input/")),
                    "disable acknowledged before closing evdev leases"
                );
                disabling = false;
                send(&mut socket, SERVER | 9, &[]);
                send(&mut socket, SERVER | 6, &[]);
                resumed.fetch_add(1, Ordering::SeqCst);
            }
            7 => send(&mut socket, SERVER | 7, &[]),
            2 => {
                assert!(
                    leases.is_empty(),
                    "session closed with live device leases: {:?}",
                    leases.keys()
                );
                send(&mut socket, SERVER | 2, &[]);
                return;
            }
            _ => panic!("unexpected seatd opcode {opcode}"),
        }
    }
}

type RelativeMotion = (u64, (f64, f64), (f64, f64));

#[derive(Default)]
struct Probe {
    diagnostic: Option<std::path::PathBuf>,
    compositor_pid: Option<u32>,
    image_capture: capture::Capture,
    layers: layer::Layers,
    capture: pointer_capture::Capture,
    gestures: gestures::Gestures,
    touch: touch::Touch,
    dnd: dnd::Dnd,
    idle: idle::Idle,
    power: output_power::Power,
    lock_test: session_lock::LockState,
    output_heads: HashMap<u32, multi_output::Head>,
    output_layout: multi_output::LayoutControl,
    output_mode: Option<(i32, i32)>,
    output_global: Option<u32>,
    output_generation: usize,
    surface_transforms: HashMap<wayland_client::backend::ObjectId, wl_output::Transform>,
    globals: HashMap<u32, String>,
    window_bounds: HashMap<u32, (i32, i32)>,
    compositor: Option<wl_compositor::WlCompositor>,
    dmabuf: Option<gpu_buffer::manager::ZwpLinuxDmabufV1>,
    syncobj: Option<gpu_sync::manager::WpLinuxDrmSyncobjManagerV1>,
    subcompositor: Option<wl_subcompositor::WlSubcompositor>,
    shm: Option<wl_shm::WlShm>,
    xdg: Option<xdg_wm_base::XdgWmBase>,
    dialogs: Option<wayland_protocols::xdg::dialog::v1::client::xdg_wm_dialog_v1::XdgWmDialogV1>,
    pointer: Option<wl_pointer::WlPointer>,
    seat: Option<wl_seat::WlSeat>,
    activation: Option<xdg_activation_v1::XdgActivationV1>,
    activation_token: Option<String>,
    presentation: Option<wp_presentation::WpPresentation>,
    presentation_clock: Option<u32>,
    presented: HashMap<u32, (Duration, u32, u64, wp_presentation_feedback::Kind)>,
    expected_discard: Option<u32>,
    discarded: Vec<u32>,
    presentation_outputs: HashMap<u32, Vec<u32>>,
    relative_pointer: Option<zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1>,
    relative_motions: Vec<RelativeMotion>,
    pointer_position: Option<(f64, f64)>,
    pointer_motions: usize,
    released_buttons: usize,
    last_button: Option<(u32, wl_pointer::ButtonState)>,
    button_serial: Option<u32>,
    cursor_shapes: Option<wp_cursor_shape_manager_v1::WpCursorShapeManagerV1>,
    pointer_enter: Option<u32>,
    pointer_enters: usize,
    pointer_surface: Option<u32>,
    focus: Option<u32>,
    focus_changes: usize,
    configured: Vec<u32>,
    suspensions: HashMap<u32, Vec<bool>>,
    window_configurations: HashMap<u32, (i32, i32, bool)>,
    resize_history: Vec<(u32, i32)>,
    frames: usize,
    keys: Vec<(u32, u32)>,
    key_serial: Option<u32>,
    keyboard_state: Option<xkb::State>,
    keyboard_group: u32,
    decoded_keys: Vec<(u32, u32, String)>,
    key_releases: Vec<(u32, u32)>,
    buttons: Vec<(u32, u32)>,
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
        if let wl_registry::Event::GlobalRemove { name } = event {
            state.globals.remove(&name);
            if let Some(head) = state.output_heads.remove(&name) {
                head.output.release();
            }
            if state.output_global == Some(name) {
                state.output_global = None;
                state.output_mode = None;
                state.lock_test.output.take().unwrap();
            }
            return;
        }
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            state.globals.insert(name, interface.clone());
            match interface.as_str() {
                "wp_linux_drm_syncobj_manager_v1" => {
                    assert_eq!(version, 1);
                    state.syncobj = Some(registry.bind(name, 1, qh, ()));
                }
                "zwp_linux_dmabuf_v1" => {
                    assert_eq!(version, 6);
                    state.dmabuf = Some(registry.bind(name, 6, qh, ()));
                }
                "ext_output_image_capture_source_manager_v1" => {
                    assert_eq!(version, 1);
                    state.image_capture.sources = Some(registry.bind(name, 1, qh, ()));
                }
                "ext_image_copy_capture_manager_v1" => {
                    assert_eq!(version, 1);
                    state.image_capture.manager = Some(registry.bind(name, 1, qh, ()));
                }
                "zwlr_layer_shell_v1" => {
                    assert_eq!(version, 5);
                    state.layers.manager = Some(registry.bind(name, 5, qh, ()));
                }
                "xdg_toplevel_drag_manager_v1" => {
                    assert_eq!(version, 1);
                    state.dnd.toplevel_drag = Some(registry.bind(name, 1, qh, ()));
                }
                "wl_data_device_manager" => {
                    assert_eq!(version, 3);
                    state.dnd.manager = Some(registry.bind(name, 3, qh, ()));
                }
                "zwp_pointer_gestures_v1" => {
                    assert_eq!(version, 3);
                    state.gestures.manager = Some(registry.bind(name, 3, qh, ()));
                }
                "zwlr_output_power_manager_v1" => {
                    assert_eq!(version, 1);
                    state.power.manager = Some(registry.bind(name, 1, qh, ()));
                }
                "zwlr_output_manager_v1" => {
                    state.output_layout.manager = Some(registry.bind(name, 1, qh, ()));
                }
                "zwp_idle_inhibit_manager_v1" => {
                    assert_eq!(version, 1);
                    state.idle.inhibit = Some(registry.bind(name, 1, qh, ()));
                }
                "ext_idle_notifier_v1" => {
                    assert_eq!(version, 2);
                    state.idle.manager = Some(registry.bind(name, 2, qh, ()));
                }
                "ext_session_lock_manager_v1" => {
                    assert_eq!(version, 1);
                    state.lock_test.manager = Some(registry.bind(name, 1, qh, ()));
                }
                "zwp_pointer_constraints_v1" => {
                    assert_eq!(version, 1);
                    state.capture.constraints = Some(registry.bind(name, 1, qh, ()));
                }
                "zwp_keyboard_shortcuts_inhibit_manager_v1" => {
                    state.capture.inhibit = Some(registry.bind(name, 1, qh, ()));
                }
                "zwp_relative_pointer_manager_v1" => {
                    assert_eq!(version, 1);
                    state.relative_pointer = Some(registry.bind(name, 1, qh, ()));
                }
                "wp_presentation" => {
                    assert_eq!(version, 2);
                    state.presentation = Some(registry.bind(name, 2, qh, ()));
                }
                "wl_output" => {
                    state.output_generation += 1;
                    state.output_global = Some(name);
                    let output: wl_output::WlOutput = registry.bind(name, 4, qh, ());
                    state.lock_test.output = Some(output.clone());
                    state
                        .output_heads
                        .insert(name, multi_output::Head::new(output));
                }
                "wl_compositor" => {
                    assert_eq!(version, 6);
                    state.compositor = Some(registry.bind(name, 6, qh, ()));
                }
                "wl_subcompositor" => state.subcompositor = Some(registry.bind(name, 1, qh, ())),
                "wp_alpha_modifier_v1" => {
                    assert_eq!(version, 1);
                    state.layers.alpha = Some(registry.bind(name, 1, qh, ()));
                }
                "wl_shm" => state.shm = Some(registry.bind(name, 2, qh, ())),
                "wp_single_pixel_buffer_manager_v1" => {
                    assert_eq!(version, 1);
                    state.layers.pixels = Some(registry.bind(name, 1, qh, ()));
                }
                "wp_viewporter" => {
                    assert_eq!(version, 1);
                    state.layers.viewporter = Some(registry.bind(name, 1, qh, ()));
                }
                "wp_commit_timing_manager_v1" => {
                    assert_eq!(version, 1);
                    state.layers.timing = Some(registry.bind(name, 1, qh, ()));
                }
                "wp_fifo_manager_v1" => {
                    assert_eq!(version, 1);
                    state.layers.fifo = Some(registry.bind(name, 1, qh, ()));
                }
                "xdg_wm_base" => state.xdg = Some(registry.bind(name, 7, qh, ())),
                "xdg_wm_dialog_v1" => {
                    assert_eq!(version, 1);
                    state.dialogs = Some(registry.bind(name, 1, qh, ()));
                }
                "xdg_activation_v1" => state.activation = Some(registry.bind(name, 1, qh, ())),
                "wp_cursor_shape_manager_v1" => {
                    state.cursor_shapes = Some(registry.bind(name, 2, qh, ()));
                }
                "wl_seat" => {
                    let seat: wl_seat::WlSeat = registry.bind(name, 9, qh, ());
                    seat.get_keyboard(qh, ());
                    state.pointer = Some(seat.get_pointer(qh, ()));
                    state.seat = Some(seat);
                }
                _ => (),
            }
        }
    }
}
impl Dispatch<wl_keyboard::WlKeyboard, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Keymap { fd, size, .. } => {
                let mut bytes = vec![0; size as usize];
                File::from(fd).read_exact_at(&mut bytes, 0).unwrap();
                assert_eq!(bytes.pop(), Some(0));
                let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
                let map = xkb::Keymap::new_from_string(
                    &context,
                    String::from_utf8(bytes).unwrap(),
                    xkb::KEYMAP_FORMAT_TEXT_V1,
                    xkb::KEYMAP_COMPILE_NO_FLAGS,
                )
                .unwrap();
                state.keyboard_state = Some(xkb::State::new(&map));
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                state.keyboard_group = group;
                state.keyboard_state.as_mut().unwrap().update_mask(
                    mods_depressed,
                    mods_latched,
                    mods_locked,
                    0,
                    0,
                    group,
                );
            }
            wl_keyboard::Event::Enter { surface, .. } => {
                state.focus = Some(surface.id().protocol_id());
                state.focus_changes += 1;
            }
            wl_keyboard::Event::Leave { .. } => state.focus = None,
            wl_keyboard::Event::Key {
                key,
                serial,
                state: wayland_client::WEnum::Value(wl_keyboard::KeyState::Pressed),
                ..
            } => {
                let target = state.focus.unwrap();
                state.key_serial = Some(serial);
                state.keys.push((target, key));
                let text = state
                    .keyboard_state
                    .as_ref()
                    .unwrap()
                    .key_get_utf8(xkb::Keycode::new(key + 8));
                state.decoded_keys.push((target, key, text));
            }
            wl_keyboard::Event::Key {
                key,
                state: wayland_client::WEnum::Value(wl_keyboard::KeyState::Released),
                ..
            } => state.key_releases.push((state.focus.unwrap(), key)),
            _ => (),
        }
    }
}
impl Dispatch<wl_pointer::WlPointer, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                serial,
                surface,
                surface_x,
                surface_y,
            } => {
                state.pointer_enters += 1;
                state.pointer_enter = Some(serial);
                state.pointer_surface = Some(surface.id().protocol_id());
                state.pointer_position = Some((surface_x, surface_y));
            }
            wl_pointer::Event::Leave { .. } => state.pointer_surface = None,
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                state.pointer_position = Some((surface_x, surface_y));
                state.pointer_motions += 1;
            }
            wl_pointer::Event::Button {
                state: wayland_client::WEnum::Value(wl_pointer::ButtonState::Released),
                button,
                ..
            } => {
                state.last_button = Some((button, wl_pointer::ButtonState::Released));
                state.released_buttons += 1;
            }
            wl_pointer::Event::Button {
                serial,
                button,
                state: wayland_client::WEnum::Value(wl_pointer::ButtonState::Pressed),
                ..
            } => {
                state.last_button = Some((button, wl_pointer::ButtonState::Pressed));
                state.button_serial = Some(serial);
                state.buttons.push((state.focus.unwrap(), button));
            }
            _ => (),
        }
    }
}
delegate_noop!(Probe: xdg_activation_v1::XdgActivationV1);
impl Dispatch<wl_output::WlOutput, ()> for Probe {
    fn event(
        state: &mut Self,
        output: &wl_output::WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state
            .output_heads
            .values_mut()
            .find(|head| head.output == *output)
            .unwrap()
            .event(&event);
        if let wl_output::Event::Mode {
            flags: wayland_client::WEnum::Value(flags),
            width,
            height,
            ..
        } = event
            && flags.contains(wl_output::Mode::Current)
        {
            state.output_mode = Some((width, height));
        }
    }
}
delegate_noop!(Probe: zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1);
impl Dispatch<zwp_relative_pointer_v1::ZwpRelativePointerV1, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &zwp_relative_pointer_v1::ZwpRelativePointerV1,
        event: zwp_relative_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let zwp_relative_pointer_v1::Event::RelativeMotion {
            utime_hi,
            utime_lo,
            dx,
            dy,
            dx_unaccel,
            dy_unaccel,
        } = event
        else {
            unreachable!();
        };
        state.relative_motions.push((
            (u64::from(utime_hi) << 32) | u64::from(utime_lo),
            (dx, dy),
            (dx_unaccel, dy_unaccel),
        ));
    }
}
impl Dispatch<wp_presentation::WpPresentation, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &wp_presentation::WpPresentation,
        event: wp_presentation::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_presentation::Event::ClockId { clk_id } = event {
            state.presentation_clock = Some(clk_id);
        }
    }
}
impl Dispatch<wp_presentation_feedback::WpPresentationFeedback, u32> for Probe {
    fn event(
        state: &mut Self,
        _: &wp_presentation_feedback::WpPresentationFeedback,
        event: wp_presentation_feedback::Event,
        tag: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wp_presentation_feedback::Event::SyncOutput { output } => {
                state
                    .presentation_outputs
                    .entry(*tag)
                    .or_default()
                    .push(output.id().protocol_id());
            }
            wp_presentation_feedback::Event::Presented {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
                refresh,
                seq_hi,
                seq_lo,
                flags,
            } => {
                assert!(tv_nsec < 1_000_000_000);
                let time =
                    Duration::new((u64::from(tv_sec_hi) << 32) | u64::from(tv_sec_lo), tv_nsec);
                let sequence = (u64::from(seq_hi) << 32) | u64::from(seq_lo);
                assert!(
                    state
                        .presented
                        .insert(
                            *tag,
                            (time, refresh, sequence, flags.into_result().unwrap())
                        )
                        .is_none()
                );
            }
            wp_presentation_feedback::Event::Discarded => {
                assert_eq!(
                    state.expected_discard,
                    Some(*tag),
                    "visible native update {tag} was discarded"
                );
                assert!(!state.presented.contains_key(tag));
                state.discarded.push(*tag);
            }
            _ => unreachable!(),
        }
    }
}
impl Dispatch<xdg_activation_token_v1::XdgActivationTokenV1, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &xdg_activation_token_v1::XdgActivationTokenV1,
        event: xdg_activation_token_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_activation_token_v1::Event::Done { token } = event {
            state.activation_token = Some(token);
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
impl Dispatch<xdg_surface::XdgSurface, u32> for Probe {
    fn event(
        state: &mut Self,
        surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
            state.configured.push(*id);
        }
    }
}
impl Dispatch<wl_callback::WlCallback, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.frames += 1;
    }
}

impl Dispatch<wl_surface::WlSurface, ()> for Probe {
    fn event(
        state: &mut Self,
        surface: &wl_surface::WlSurface,
        event: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_surface::Event::PreferredBufferTransform { transform } = event {
            state
                .surface_transforms
                .insert(surface.id(), transform.into_result().unwrap());
        }
    }
}
delegate_noop!(Probe: ignore wl_shm::WlShm);
delegate_noop!(Probe: ignore wl_shm_pool::WlShmPool);
delegate_noop!(Probe: ignore wl_buffer::WlBuffer);
delegate_noop!(Probe: ignore wl_compositor::WlCompositor);
delegate_noop!(Probe: wl_subcompositor::WlSubcompositor);
delegate_noop!(Probe: wl_subsurface::WlSubsurface);

delegate_noop!(Probe: ignore wp_cursor_shape_manager_v1::WpCursorShapeManagerV1);
delegate_noop!(Probe: ignore wp_cursor_shape_device_v1::WpCursorShapeDeviceV1);

fn client_failed(state: &Probe, error: impl std::fmt::Debug) -> ! {
    diagnostics::process(state.compositor_pid);
    let diagnostic = state
        .diagnostic
        .as_ref()
        .map(|path| std::fs::read_to_string(path).unwrap())
        .unwrap_or_default();
    panic!("native client failed: {error:?}\n{diagnostic}");
}

fn until(
    connection: &Connection,
    queue: &mut EventQueue<Probe>,
    state: &mut Probe,
    mut predicate: impl FnMut(&Probe) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        queue
            .dispatch_pending(state)
            .unwrap_or_else(|error| client_failed(state, error));
        if predicate(state) {
            return;
        }
        if Instant::now() >= deadline
            && let Some(path) = &state.diagnostic
        {
            diagnostics::process(state.compositor_pid);
            eprintln!(
                "Owned compositor log:\n{}",
                std::fs::read_to_string(path).unwrap()
            );
        }
        assert!(
            Instant::now() < deadline,
            "native session did not reach expected client state: output={:?}, generation={}, mode={:?}, focus={:?}, frames={}, keys={:?}, pointer={:?}, enters={}, buttons={:?}, releases={}",
            state.output_global,
            state.output_generation,
            state.output_mode,
            state.focus,
            state.frames,
            state.keys,
            state.pointer_surface,
            state.pointer_enters,
            state.buttons,
            state.released_buttons
        );
        connection
            .flush()
            .unwrap_or_else(|error| client_failed(state, error));
        if let Some(guard) = queue.prepare_read() {
            let mut fds = [PollFd::new(connection, PollFlags::IN)];
            poll(
                &mut fds,
                Some(&Timespec {
                    tv_sec: 0,
                    tv_nsec: 100_000_000,
                }),
            )
            .unwrap();
            if fds[0].revents().contains(PollFlags::IN) {
                guard
                    .read()
                    .unwrap_or_else(|error| client_failed(state, error));
            }
        }
    }
}
fn marker(name: &str) {
    println!("NATIVE_PHASE {name}");
    std::io::stdout().flush().unwrap();
}

fn wait_keyboard_led(indicator: &str, enabled: bool) {
    let leds: Vec<_> = std::fs::read_dir("/sys/class/leds")
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .ends_with(&format!("::{indicator}"))
                && std::fs::read_to_string(path.join("device/name"))
                    .is_ok_and(|name| name.contains("Virtio Keyboard"))
        })
        .collect();
    assert!(
        !leds.is_empty(),
        "guest virtio keyboard lacks {indicator} LED"
    );
    let expected = if enabled { "1" } else { "0" };
    let deadline = Instant::now() + Duration::from_secs(5);
    while !leds.iter().all(|path| {
        std::fs::read_to_string(path.join("brightness"))
            .unwrap()
            .trim()
            == expected
    }) {
        assert!(
            Instant::now() < deadline,
            "{indicator} LED did not become {expected}"
        );
        thread::sleep(Duration::from_millis(2));
    }
}

fn rejected_connector_retires_device_owners() {
    let directory = tempfile::tempdir().unwrap();
    let seat_socket = directory.path().join("seat.sock");
    let wayland_socket = directory.path().join("wayland.sock");
    let listener = UnixListener::bind(&seat_socket).unwrap();
    let broker = thread::spawn(move || broker(listener, Arc::new(AtomicUsize::new(0))));
    let mut child = ChildGuard(
        Command::new(std::env::var_os("AFAR_NATIVE_BINARY").unwrap())
            .args([
                "--drm-device",
                "/dev/dri/card0",
                "--connector",
                "Missing-connector",
                "--socket",
            ])
            .arg(&wayland_socket)
            .env("LIBSEAT_BACKEND", "seatd")
            .env("SEATD_SOCK", seat_socket)
            .stdin(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            assert!(!status.success());
            break;
        }
        assert!(
            Instant::now() < deadline,
            "rejected connector did not retire the session"
        );
        thread::sleep(Duration::from_millis(10));
    }
    let mut error = String::new();
    child
        .0
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut error)
        .unwrap();
    assert!(
        error.contains("connector Missing-connector not found; available: Virtual-1"),
        "unexpected startup failure: {error}"
    );
    assert!(
        !wayland_socket.exists(),
        "failed session retained its listening socket"
    );
    broker.join().unwrap();
    println!("native session: rejected connector retires discovery, graphics and seat leases");
}

fn main() {
    assert_eq!(
        std::env::var("AFAR_NATIVE_GUEST").as_deref(),
        Ok("1"),
        "run only in the isolated virtio GPU/input guest"
    );
    if let Some(mode @ ("--multi-output" | "--automatic-outputs")) =
        std::env::args().nth(1).as_deref()
    {
        multi_output::run(mode == "--automatic-outputs");
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("--output-owners") {
        output_owners::run();
        return;
    }
    assert_eq!(
        std::fs::read_to_string("/sys/class/drm/card0/device/vendor")
            .unwrap()
            .trim(),
        "0x1af4"
    );
    if std::env::args().nth(1).as_deref() == Some("--layer-shell-client") {
        layer::client();
        return;
    }
    rejected_connector_retires_device_owners();
    let directory = tempfile::tempdir().unwrap();
    let seat_socket = directory.path().join("seat.sock");
    let wayland_socket = directory.path().join("wayland.sock");
    let listener = UnixListener::bind(&seat_socket).unwrap();
    let resumed = Arc::new(AtomicUsize::new(0));
    let broker_resumed = resumed.clone();
    let broker = thread::spawn(move || broker(listener, broker_resumed));
    let executable = std::env::var_os("AFAR_NATIVE_BINARY").unwrap();
    let error_path = directory.path().join("afar.log");
    let shell_ready = directory.path().join("shell.ready");
    let shell = directory.path().join("shell");
    std::fs::write(
        &shell,
        b"#!/bin/bash\nexec \"$AFAR_NATIVE_TEST_BINARY\" --layer-shell-client\n",
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let config_path = directory.path().join("interaction.kdl");
    let mut config = include_str!("direct_session/bindings.kdl").to_owned();
    config.push_str(&format!(
        "\nspawn-at-startup {:?}\n",
        shell.to_str().unwrap()
    ));
    let vt_remapping = std::env::var("AFAR_NATIVE_VT_REMAP").as_deref() == Ok("1");
    let mut command = Command::new(executable);
    command.env(
        "RUST_LOG",
        std::env::var("AFAR_NATIVE_LOG").unwrap_or_else(|_| "warn,afar=info,afar_core=info".into()),
    );
    command.arg("--config").arg(&config_path);
    command
        .env("AFAR_NATIVE_TEST_BINARY", std::env::current_exe().unwrap())
        .env("AFAR_NATIVE_SHELL_READY", &shell_ready)
        .env("XKB_DEFAULT_RULES", "evdev")
        .env("XKB_DEFAULT_MODEL", "pc105")
        .env("XKB_DEFAULT_LAYOUT", "us,ru")
        .env("XKB_DEFAULT_VARIANT", "")
        .env(
            "XKB_DEFAULT_OPTIONS",
            if vt_remapping {
                "grp:menu_toggle,ctrl:swapcaps"
            } else {
                "grp:menu_toggle"
            },
        );
    command
        .args([
            "--drm-device",
            "/dev/dri/card0",
            "--connector",
            "Virtual-1",
            "--socket",
        ])
        .arg(&wayland_socket)
        .env("LIBSEAT_BACKEND", "seatd")
        .env("SEATD_SOCK", seat_socket)
        .env("XDG_CONFIG_HOME", directory.path().join("config"))
        .env("XDG_CACHE_HOME", directory.path().join("cache"))
        .env("XDG_DATA_HOME", directory.path().join("data"))
        .env("XDG_STATE_HOME", directory.path().join("state"))
        .stdin(Stdio::null())
        .stderr(Stdio::from(File::create(&error_path).unwrap()));
    if let Some(executable) = std::env::var_os("AFAR_NATIVE_INPUT_METHOD")
        && std::env::var("AFAR_NATIVE_GPU_STRESS").as_deref() != Ok("1")
        && std::env::var_os("AFAR_NATIVE_NESTED_RETIREMENT_TEST").is_none()
    {
        command.env("WAYLAND_DEBUG", "client");
        config.push_str(&format!(
            "spawn-at-startup {:?}\n",
            executable.to_str().unwrap()
        ));
    }
    std::fs::write(&config_path, config).unwrap();
    let mut child = ChildGuard(command.spawn().unwrap());
    let deadline = Instant::now() + Duration::from_secs(10);
    while !wayland_socket.exists() {
        assert!(Instant::now() < deadline);
        assert!(
            child.0.try_wait().unwrap().is_none(),
            "native session exited at startup"
        );
        thread::sleep(Duration::from_millis(10));
    }
    while !shell_ready.exists()
        || !std::fs::read_to_string(&error_path)
            .unwrap()
            .contains("exit_status: 0")
    {
        assert!(
            Instant::now() < deadline && child.0.try_wait().unwrap().is_none(),
            "native shell acceptance failed: {}",
            std::fs::read_to_string(&error_path).unwrap()
        );
        thread::sleep(Duration::from_millis(2));
    }
    println!(
        "native session: public layer shell, FIFO refresh gates, timed single-pixel content, alpha blending and output capture pixels, cursor options, presentation timestamps and remapping passed"
    );
    let control_socket = afar_control::select_endpoint(
        None,
        None,
        std::env::var_os("XDG_RUNTIME_DIR").map(Into::into),
    )
    .unwrap();
    let hello = afar_control::Client::connect(&control_socket)
        .unwrap()
        .hello()
        .unwrap();
    assert_eq!(hello.backend, afar_control::Backend::Direct);
    assert_eq!(hello.actions, afar_control::ACTIONS);
    println!("native session: default control endpoint discovery and direct-backend hello passed");
    if std::env::var("AFAR_NATIVE_REVIEW").as_deref() == Ok("1") {
        native_client::run(&wayland_socket, directory.path());
        shutdown(&mut child, broker, &wayland_socket, &error_path);
        return;
    }
    let connection =
        Connection::from_socket(UnixStream::connect(&wayland_socket).unwrap()).unwrap();
    let mut queue = connection.new_event_queue();
    let qh = queue.handle();
    connection.display().get_registry(&qh, ());
    let mut state = Probe {
        diagnostic: Some(error_path.clone()),
        compositor_pid: Some(child.0.id()),
        ..Default::default()
    };
    queue.roundtrip(&mut state).unwrap();
    queue.roundtrip(&mut state).unwrap();
    assert!(
        state.layers.manager.is_some()
            && state.image_capture.manager.is_some()
            && state.image_capture.sources.is_some(),
        "desktop globals must be usable through the ordinary Wayland listener"
    );
    let _relative = state
        .relative_pointer
        .as_ref()
        .unwrap()
        .get_relative_pointer(state.pointer.as_ref().unwrap(), &qh, ());
    let mut windows = Vec::new();
    for color in [0xffff0000u32, 0xff0000ff] {
        let surface = state.compositor.as_ref().unwrap().create_surface(&qh, ());
        let id = surface.id().protocol_id();
        let xdg = state
            .xdg
            .as_ref()
            .unwrap()
            .get_xdg_surface(&surface, &qh, id);
        let toplevel = xdg.get_toplevel(&qh, ());
        toplevel.set_title("Afar native session regression".into());
        surface.commit();
        until(&connection, &mut queue, &mut state, |state| {
            state.configured.contains(&id)
        });
        assert_eq!(
            state
                .window_bounds
                .get(&toplevel.id().protocol_id())
                .copied(),
            state.output_mode
        );
        let mut file = File::from(memfd_create("native-session", MemfdFlags::CLOEXEC).unwrap());
        let bytes: Vec<_> = std::iter::repeat_n(color.to_ne_bytes(), 64 * 64)
            .flatten()
            .collect();
        file.write_all(&bytes).unwrap();
        let pool =
            state
                .shm
                .as_ref()
                .unwrap()
                .create_pool(file.as_fd(), bytes.len() as i32, &qh, ());
        let buffer = pool.create_buffer(0, 64, 64, 256, wl_shm::Format::Argb8888, &qh, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, 64, 64);
        surface.frame(&qh, ());
        state
            .presentation
            .as_ref()
            .unwrap()
            .feedback(&surface, &qh, id);
        surface.commit();
        windows.push((surface, xdg, toplevel, buffer, pool, file));
    }
    let first = windows[0].0.id().protocol_id();
    let second = windows[1].0.id().protocol_id();
    until(&connection, &mut queue, &mut state, |state| {
        state.frames >= 2 && state.focus == Some(second) && state.presented.len() == 2
    });
    println!(
        "native session: initial toplevel bounds precede configure and match the native output at unit scale"
    );
    let mut control = afar_control::Client::connect(&control_socket).unwrap();
    let desktop = control.call("state.get", afar_control::json!({})).unwrap();
    let initial_revision = desktop["revision"]
        .as_str()
        .unwrap()
        .parse::<u64>()
        .unwrap();
    assert!(initial_revision >= 1);
    assert_eq!(desktop["windows"].as_array().unwrap().len(), 2);
    let first_handle = desktop["windows"][0]["id"].clone();
    let second_handle = desktop["windows"][1]["id"].clone();
    assert_ne!(first_handle, second_handle);
    assert_eq!(desktop["focused_window"], second_handle);
    for window in desktop["windows"].as_array().unwrap() {
        assert_eq!(window["title"], "Afar native session regression");
        assert_eq!(window["backend"], "wayland");
        assert_eq!(window["geometry"]["width"], 64);
        assert_eq!(window["geometry"]["height"], 64);
        assert!(window["pending"].is_null());
    }
    assert_eq!(desktop["active"], true);
    assert_eq!(desktop["locked"], false);
    assert!(desktop["outputs"][0]["name"].as_str().is_some());
    assert!(desktop["outputs"][0]["pixel_width"].as_i64().unwrap() > 0);
    assert_eq!(
        control.call("state.get", afar_control::json!({})).unwrap(),
        desktop
    );
    assert!(matches!(
        control.call("state.get", afar_control::json!({"extra":true})),
        Err(afar_control::ClientError::Server(error)) if error.code == "invalid_params"
    ));
    assert_eq!(
        control.hello().unwrap().backend,
        afar_control::Backend::Direct
    );
    println!(
        "native session: coherent control snapshots, stable idle revision, strict query params and continued connection passed"
    );

    if let Some(binary) = std::env::var_os("AFAR_NATIVE_CONTROL_BINARY") {
        let result = Command::new(binary)
            .arg("state")
            .env("AFAR_CONTROL_SOCKET", &control_socket)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let state: afar_control::Value = std::str::from_utf8(&result.stdout)
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(state, desktop);
        println!(
            "native session: afar-ctl state queries the running compositor through its inherited endpoint"
        );
    }
    control::run(
        &connection,
        &mut queue,
        &mut state,
        &mut control,
        &control_socket,
        &windows[0].3,
    );
    assert_eq!(
        state.presentation_clock,
        Some(rustix::time::ClockId::Monotonic as u32)
    );
    for id in [first, second] {
        let (time, refresh, sequence, flags) = state.presented[&id];
        let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
        let now = Duration::new(now.tv_sec as u64, now.tv_nsec as u32);
        assert!(!time.is_zero() && time <= now && now - time < Duration::from_secs(5));
        assert!(refresh > 0 && sequence > 0);
        assert!(flags.contains(
            wp_presentation_feedback::Kind::Vsync | wp_presentation_feedback::Kind::HwCompletion
        ));
        assert!(!flags.contains(wp_presentation_feedback::Kind::ZeroCopy));
        assert_eq!(state.presentation_outputs[&id].len(), 1);
    }
    // Feedback alone must pace an unchanged scanout without a wl_surface.frame.
    let previous = state.presented[&second];
    state
        .presentation
        .as_ref()
        .unwrap()
        .feedback(&windows[1].0, &qh, 0);
    windows[1].0.commit();
    until(&connection, &mut queue, &mut state, |state| {
        state.presented.contains_key(&0)
    });
    assert!(state.presented[&0].0 > previous.0 && state.presented[&0].2 > previous.2);
    println!(
        "native session: presentation feedback follows completed flips, including unchanged content"
    );
    if let Some(test) = std::env::var_os("AFAR_NATIVE_NESTED_RETIREMENT_TEST") {
        let status = Command::new(test)
            .env("WAYLAND_DISPLAY", &wayland_socket)
            .status()
            .unwrap();
        assert!(
            status.success(),
            "nested retirement regression failed: {status}"
        );
        shutdown(&mut child, broker, &wayland_socket, &error_path);
        return;
    }
    if std::env::var("AFAR_NATIVE_GPU_STRESS").as_deref() == Ok("1") {
        gpu_lifecycle::stress(
            &connection,
            &mut queue,
            &mut state,
            &qh,
            &windows[1].0,
            &windows[1].3,
            &wayland_socket,
        );
        shutdown(&mut child, broker, &wayland_socket, &error_path);
        return;
    }
    if vt_remapping {
        keyboard_layout::vt_remapping(&connection, &mut queue, &mut state, &qh, &resumed, second);
        shutdown(&mut child, broker, &wayland_socket, &error_path);
        return;
    }
    keyboard_layout::run(
        &connection,
        &mut queue,
        &mut state,
        &windows[0].0,
        &windows[1].0,
    );
    dialog::run(
        &connection,
        &mut queue,
        &mut state,
        &qh,
        (&windows[0].0, &windows[0].2),
        &windows[1].0,
    );
    navigation::run(
        &connection,
        &mut queue,
        &mut state,
        &windows[0].0,
        &windows[1].0,
        &control_socket,
    );
    windows[1].2.set_minimized();
    let second_top = windows[1].2.id().protocol_id();
    until(&connection, &mut queue, &mut state, |state| {
        state.focus == Some(first) && state.suspensions[&second_top].last() == Some(&true)
    });
    let hidden = control.call("state.get", afar_control::json!({})).unwrap();
    assert!(hidden["revision"].as_str().unwrap().parse::<u64>().unwrap() > initial_revision);
    assert_eq!(hidden["focused_window"], first_handle);
    assert_eq!(hidden["windows"].as_array().unwrap().len(), 2);
    let second_window = hidden["windows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|window| window["id"] == second_handle)
        .unwrap();
    assert_eq!(second_window["minimized"], true);
    assert_eq!(second_window["minimized_requested"], true);
    println!(
        "native session: control snapshots retain minimized lifetimes and track native focus changes"
    );
    let minimized_frame = 0xffff_1000;
    let visible_frame = 0xffff_1001;
    windows[1].0.frame(&qh, ());
    state
        .presentation
        .as_ref()
        .unwrap()
        .feedback(&windows[1].0, &qh, minimized_frame);
    windows[1].0.commit();
    state
        .presentation
        .as_ref()
        .unwrap()
        .feedback(&windows[0].0, &qh, visible_frame);
    windows[0].0.commit();
    until(&connection, &mut queue, &mut state, |state| {
        state.presented.contains_key(&visible_frame)
    });
    assert!(!state.presented.contains_key(&minimized_frame));
    let releases = state.key_releases.len();
    marker("MINIMIZE_RESTORE");
    until(&connection, &mut queue, &mut state, |state| {
        state.focus == Some(second)
            && state.presented.contains_key(&minimized_frame)
            && state.suspensions[&second_top].last() == Some(&false)
            // Finish the binding before a following phase can reuse Alt.
            && state.key_releases[releases..].contains(&(second, 56))
    });
    assert!(state.presented[&minimized_frame].0 > state.presented[&visible_frame].0);
    println!(
        "native session: minimized window withholds presentation and keyboard restoration presents retained content"
    );
    owner_pointer::run(
        &connection,
        &mut queue,
        &mut state,
        &qh,
        (&windows[1].0, &windows[1].2, &windows[1].3),
    );
    configuration::run(
        &connection,
        &mut queue,
        &mut state,
        &qh,
        (&windows[1].0, &windows[1].2, &windows[1].3),
        &config_path,
        &error_path,
    );
    layout::run(
        &connection,
        &mut queue,
        &mut state,
        &qh,
        &[
            (&windows[0].0, &windows[0].2, &windows[0].3),
            (&windows[1].0, &windows[1].2, &windows[1].3),
        ],
        &config_path,
    );
    keyboard_repeat::run(
        &connection,
        &mut queue,
        &mut state,
        &qh,
        (&windows[1].0, &windows[1].2, &windows[1].3),
    );
    let previous_resume = resumed.load(Ordering::SeqCst);
    let before = state.suspensions[&second_top].len();
    marker("SUSPEND_VT");
    until(&connection, &mut queue, &mut state, |state| {
        let states = &state.suspensions[&second_top][before..];
        resumed.load(Ordering::SeqCst) > previous_resume
            && states.contains(&true)
            && states.last() == Some(&false)
    });
    let previous = state.frames;
    windows[1].0.frame(&qh, ());
    windows[1].0.commit();
    until(&connection, &mut queue, &mut state, |state| {
        state.frames > previous && state.focus == Some(second)
    });
    println!(
        "native session: suspended configure follows VT pause and resume before client frame pacing restarts"
    );
    marker("CAPS_ON");
    wait_keyboard_led("capslock", true);
    marker("CAPS_OFF");
    wait_keyboard_led("capslock", false);
    marker("KEY_A");
    until(&connection, &mut queue, &mut state, |state| {
        state.keys.contains(&(second, 30))
    });
    marker("FOCUS_FIRST");
    until(&connection, &mut queue, &mut state, |state| {
        state.focus == Some(first)
    });
    marker("KEY_B");
    until(&connection, &mut queue, &mut state, |state| {
        state.keys.contains(&(first, 48))
    });
    marker("MOVE_FIRST");
    until(&connection, &mut queue, &mut state, |state| {
        state.pointer_surface == Some(second)
    });
    marker("CLICK_SECOND");
    until(&connection, &mut queue, &mut state, |state| {
        state.buttons.contains(&(second, 272))
    });
    let activation = state.activation.as_ref().unwrap().clone();
    gestures::run(
        &connection,
        &mut queue,
        &mut state,
        &qh,
        child.0.id(),
        second,
    );
    touch::run(
        &connection,
        &mut queue,
        &mut state,
        &qh,
        child.0.id(),
        (&windows[1].0, &windows[1].2, &windows[0].0),
    );
    pointer_capture::run(&connection, &mut queue, &mut state, &windows[1].0, &qh);
    let token = activation.get_activation_token(&qh, ());
    token.set_serial(state.button_serial.unwrap(), state.seat.as_ref().unwrap());
    token.set_surface(&windows[1].0);
    token.commit();
    until(&connection, &mut queue, &mut state, |state| {
        state.activation_token.is_some()
    });
    let value = state.activation_token.take().unwrap();
    token.destroy();
    activation.activate(value.clone(), &windows[0].0);
    until(&connection, &mut queue, &mut state, |state| {
        state.focus == Some(first)
    });
    activation.activate(value, &windows[1].0);
    queue.roundtrip(&mut state).unwrap();
    assert_eq!(
        state.focus,
        Some(first),
        "an activation token cannot be replayed"
    );
    println!("native session: delivered pointer input authorizes one shared focus command");
    let cursor = state.compositor.as_ref().unwrap().create_surface(&qh, ());
    let mut cursor_file = File::from(memfd_create("native-cursor", MemfdFlags::CLOEXEC).unwrap());
    cursor_file.write_all(&[255u8; 8 * 8 * 4]).unwrap();
    let cursor_pool =
        state
            .shm
            .as_ref()
            .unwrap()
            .create_pool(cursor_file.as_fd(), 8 * 8 * 4, &qh, ());
    let cursor_buffer = cursor_pool.create_buffer(0, 8, 8, 32, wl_shm::Format::Argb8888, &qh, ());
    state
        .pointer
        .as_ref()
        .unwrap()
        .set_cursor(state.pointer_enter.unwrap(), Some(&cursor), 1, 2);
    cursor.attach(Some(&cursor_buffer), 0, 0);
    cursor.damage_buffer(0, 0, 8, 8);
    cursor.commit();
    let previous = state.frames;
    windows[1].0.frame(&qh, ());
    windows[1].0.commit();
    until(&connection, &mut queue, &mut state, |state| {
        state.frames > previous
    });
    let shape =
        state
            .cursor_shapes
            .as_ref()
            .unwrap()
            .get_pointer(state.pointer.as_ref().unwrap(), &qh, ());
    for named in [
        wp_cursor_shape_device_v1::Shape::Text,
        wp_cursor_shape_device_v1::Shape::AllResize,
    ] {
        shape.set_shape(state.pointer_enter.unwrap(), named);
        let previous = state.frames;
        windows[1].0.frame(&qh, ());
        windows[1].0.commit();
        until(&connection, &mut queue, &mut state, |state| {
            state.frames > previous
        });
    }
    shape.destroy();
    top_edge::run(
        &connection,
        &mut queue,
        &mut state,
        &qh,
        (&windows[1].0, &windows[1].2, &windows[1].3),
    );
    let presses = state.buttons.len();
    marker("RELATIVE_GRAB_DOWN");
    until(&connection, &mut queue, &mut state, |state| {
        state.buttons.len() > presses
    });
    let before = state.relative_motions.len();
    marker("RELATIVE_EDGE");
    until(&connection, &mut queue, &mut state, |state| {
        state.relative_motions.len() > before
    });
    let edge = state.pointer_position.unwrap();
    let before = state.relative_motions.len();
    marker("RELATIVE_EDGE_AGAIN");
    until(&connection, &mut queue, &mut state, |state| {
        state.relative_motions.len() > before
    });
    let (time, accelerated, unaccelerated) = *state.relative_motions.last().unwrap();
    assert_eq!(state.pointer_position, Some(edge));
    assert!(time > 0 && accelerated.0 > 0. && accelerated.1 > 0.);
    assert!(unaccelerated.0 > 0. && unaccelerated.1 > 0.);
    assert_eq!(state.pointer_surface, Some(second));
    let releases = state.released_buttons;
    marker("RELATIVE_GRAB_UP");
    until(&connection, &mut queue, &mut state, |state| {
        state.released_buttons > releases
    });
    println!(
        "native session: relative device motion survives output clipping and follows the implicit grab"
    );
    native_client::run(&wayland_socket, directory.path());
    let locked = session_lock::run(&connection, &mut queue, &mut state, &qh, None);
    assert_eq!(state.suspensions[&second_top].last(), Some(&true));
    marker("NUM_ON");
    wait_keyboard_led("numlock", true);
    let previous_resume = resumed.load(Ordering::SeqCst);
    marker("VT");
    until(&connection, &mut queue, &mut state, |_| {
        resumed.load(Ordering::SeqCst) > previous_resume
    });
    let previous = state.frames;
    locked.surface.frame(&qh, ());
    locked.surface.commit();
    until(&connection, &mut queue, &mut state, |state| {
        state.frames > previous && state.focus == Some(locked.surface.id().protocol_id())
    });
    marker("RESUMED");
    wait_keyboard_led("numlock", true);
    wait_keyboard_led("capslock", false);
    marker("NUM_OFF");
    wait_keyboard_led("numlock", false);
    output_power::run(
        &connection,
        &mut queue,
        &mut state,
        &locked.surface,
        &qh,
        &resumed,
    );
    locked.finish(&connection, &mut queue, &mut state);
    assert_eq!(state.suspensions[&second_top].last(), Some(&false));
    println!("native session: locked seat resume, unlock and physical keyboard indicators passed");
    output_power::lock_while_dark(&connection, &mut queue, &mut state, &qh);
    idle::run(&connection, &mut queue, &mut state, &windows[1].0, &qh);
    if std::env::var("AFAR_NATIVE_REMOVE_GPU").as_deref() == Ok("1") {
        gpu_lifecycle::run(
            &connection,
            &mut queue,
            &mut state,
            &qh,
            &windows[1].0,
            child.0.id(),
            &wayland_socket,
        );
    }
    shutdown(&mut child, broker, &wayland_socket, &error_path);
}

fn shutdown(
    child: &mut ChildGuard,
    broker: thread::JoinHandle<()>,
    wayland_socket: &std::path::Path,
    error_path: &std::path::Path,
) {
    let control_socket = afar_control::select_endpoint(
        None,
        None,
        std::env::var_os("XDG_RUNTIME_DIR").map(Into::into),
    )
    .unwrap();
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
                "unexpected native session status: {status}"
            );
            break;
        }
        if Instant::now() >= deadline {
            diagnostics::process(Some(child.0.id()));
            eprintln!(
                "native compositor diagnostics:\n{}",
                std::fs::read_to_string(error_path).unwrap()
            );
            panic!("native session did not retire its devices");
        }
        thread::sleep(Duration::from_millis(10));
    }
    let error = std::fs::read_to_string(error_path).unwrap();
    if std::env::var("AFAR_NATIVE_GPU_STRESS").as_deref() == Ok("1")
        || std::env::var_os("AFAR_NATIVE_LOG").is_some()
    {
        eprintln!("native compositor diagnostics:\n{error}");
    }
    if std::env::var_os("AFAR_NATIVE_INPUT_METHOD").is_none()
        && std::env::var("AFAR_NATIVE_REMOVE_GPU").as_deref() != Ok("1")
    {
        assert!(
            error.lines().all(|line| ["[INFO ", "[DEBUG ", "[TRACE "]
                .iter()
                .any(|prefix| line.starts_with(prefix))),
            "native session emitted errors: {error}"
        );
    }
    assert!(
        !wayland_socket.exists(),
        "session retained its listening socket"
    );
    assert!(
        !control_socket.exists(),
        "session retained its control socket"
    );
    assert!(
        !control_socket.parent().unwrap().exists(),
        "session retained its control directory"
    );
    broker.join().unwrap();
    println!(
        "native session: clean shutdown retires clients, the listening socket and all device leases"
    );
}
