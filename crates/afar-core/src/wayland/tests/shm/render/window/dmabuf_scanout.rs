use std::{
    os::unix::fs::FileExt,
    sync::{Arc, Mutex},
};

use smithay::backend::{
    allocator::{Format, Fourcc, Modifier, format::FormatSet},
    drm::DrmNode,
};
use wayland_client::WEnum;
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_dmabuf_feedback_v1::{self as feedback, TrancheFlags},
    zwp_linux_dmabuf_v1,
};

use super::*;

#[derive(Default)]
struct FeedbackGlobals {
    dmabuf: Option<zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1>,
}

type FeedbackGlobal = Arc<Mutex<FeedbackGlobals>>;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Tranche {
    device: u64,
    flags: TrancheFlags,
    formats: Vec<(u32, u64)>,
}

#[derive(Default)]
struct FeedbackLog {
    table: Vec<(u32, u64)>,
    pending_tranche_device: Option<u64>,
    pending_tranche_flags: Option<TrancheFlags>,
    pending_tranche_indices: Vec<u16>,
    current_tranches: Vec<Tranche>,
    snapshots: Vec<Vec<Tranche>>,
}

type Log = Arc<Mutex<FeedbackLog>>;

impl Dispatch<wl_registry::WlRegistry, FeedbackGlobal> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        globals: &FeedbackGlobal,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "zwp_linux_dmabuf_v1"
        {
            globals.lock().unwrap().dmabuf = Some(registry.bind(name, version.min(5), qh, ()));
        }
    }
}

impl Dispatch<feedback::ZwpLinuxDmabufFeedbackV1, Log> for Probe {
    fn event(
        _: &mut Self,
        _: &feedback::ZwpLinuxDmabufFeedbackV1,
        event: feedback::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut log = log.lock().unwrap();
        match event {
            feedback::Event::FormatTable { fd, size } => {
                let file = std::fs::File::from(fd);
                let mut bytes = vec![0u8; size as usize];
                file.read_exact_at(&mut bytes, 0).unwrap();
                log.table = bytes
                    .chunks_exact(16)
                    .map(|chunk| {
                        let code = u32::from_ne_bytes(chunk[0..4].try_into().unwrap());
                        let modifier = u64::from_ne_bytes(chunk[8..16].try_into().unwrap());
                        (code, modifier)
                    })
                    .collect();
            }
            feedback::Event::TrancheTargetDevice { device } => {
                let mut buf = [0u8; 8];
                let len = device.len().min(8);
                buf[..len].copy_from_slice(&device[..len]);
                log.pending_tranche_device = Some(u64::from_ne_bytes(buf));
            }
            feedback::Event::TrancheFlags { flags } => {
                if let WEnum::Value(flags) = flags {
                    log.pending_tranche_flags = Some(flags);
                }
            }
            feedback::Event::TrancheFormats { indices } => {
                log.pending_tranche_indices = indices
                    .chunks_exact(2)
                    .map(|chunk| u16::from_ne_bytes([chunk[0], chunk[1]]))
                    .collect();
            }
            feedback::Event::TrancheDone => {
                let indices: Vec<u16> = log.pending_tranche_indices.drain(..).collect();
                let formats = indices.into_iter().map(|idx| log.table[idx as usize]).collect();
                let device = log.pending_tranche_device.take().unwrap_or(0);
                let flags = log
                    .pending_tranche_flags
                    .take()
                    .unwrap_or(TrancheFlags::empty());
                log.current_tranches.push(Tranche {
                    device,
                    flags,
                    formats,
                });
            }
            feedback::Event::Done => {
                let tranches = std::mem::take(&mut log.current_tranches);
                log.snapshots.push(tranches);
            }
            _ => {}
        }
    }
}

#[test]
fn fullscreen_surface_receives_intersected_scanout_tranche_and_reverts_on_unfullscreen_or_rotation() {
    let mut server = WaylandServer::new().unwrap();
    let render_node = DrmNode::from_dev_id(rustix::fs::makedev(226, 128)).unwrap();
    let scanout_node = DrmNode::from_dev_id(rustix::fs::makedev(226, 0)).unwrap();

    let linear_xrgb = Format {
        code: Fourcc::Xrgb8888,
        modifier: Modifier::Linear,
    };
    let linear_argb = Format {
        code: Fourcc::Argb8888,
        modifier: Modifier::Linear,
    };
    let invalid_argb = Format {
        code: Fourcc::Argb8888,
        modifier: Modifier::Invalid,
    };
    let scanout_only_nv12 = Format {
        code: Fourcc::Nv12,
        modifier: Modifier::Linear,
    };

    let render_formats: FormatSet = [linear_xrgb, linear_argb].into_iter().collect();
    let primary_plane_formats: FormatSet = [linear_xrgb, invalid_argb, scanout_only_nv12]
        .into_iter()
        .collect();

    server.enable_dmabuf(DmabufCapabilities::for_test(render_node, render_formats).unwrap());
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            location: (0, 0).into(),
            size: (800, 600).into(),
            refresh_millihertz: 60_000,
            scale: 1.0,
            transform: Transform::Normal,
        },
    );
    let output = server.output_identity().unwrap();
    server.set_output_scanout_formats(&output, scanout_node, primary_plane_formats);

    let mut client = TestClient::connect(&mut server);
    let globals = FeedbackGlobal::default();
    client
        .connection
        .display()
        .get_registry(&client.queue.handle(), globals.clone());
    client.sync(&mut server);
    let dmabuf = globals
        .lock()
        .unwrap()
        .dmabuf
        .clone()
        .expect("zwp_linux_dmabuf_v1 must be advertised");

    let native = Native::new(&client);
    let buffer = scene::solid(&client, (800, 600), 0xff336699);
    native.map(&mut client, &mut server, &buffer);
    let id = native.id(&server, &client);
    server.place_window(&id, (0, 0).into());

    // Non-fullscreen window receives only default sampling feedback (no SCANOUT tranche).
    let log = Log::default();
    let _fb = dmabuf.get_surface_feedback(&native.surface, &client.queue.handle(), log.clone());
    client.sync(&mut server);
    {
        let snapshots = &log.lock().unwrap().snapshots;
        assert_eq!(snapshots.len(), 1);
        assert!(
            snapshots[0]
                .iter()
                .all(|tranche| !tranche.flags.contains(TrancheFlags::Scanout))
        );
    }

    // Enter fullscreen -> surface immediately receives SCANOUT tranche with ONLY
    // the valid intersection (XRGB8888 + Linear) targeted to the scanout node.
    native.top.set_fullscreen(None);
    client.sync(&mut server);
    let serial = *native.events.lock().unwrap().serials.last().unwrap();
    native.xdg.ack_configure(serial);
    native.surface.commit();
    client.sync(&mut server);
    {
        let snapshots = &log.lock().unwrap().snapshots;
        let latest = snapshots.last().unwrap();
        let scanout = latest
            .iter()
            .find(|tranche| tranche.flags.contains(TrancheFlags::Scanout))
            .expect("fullscreen surface must receive SCANOUT tranche");
        assert_eq!(scanout.device, scanout_node.dev_id());
        assert_eq!(
            scanout.formats,
            vec![(Fourcc::Xrgb8888 as u32, u64::from(Modifier::Linear))]
        );
    }

    // A second surface feedback bound while already fullscreen gets SCANOUT immediately.
    let late_log = Log::default();
    let _late_fb =
        dmabuf.get_surface_feedback(&native.surface, &client.queue.handle(), late_log.clone());
    client.sync(&mut server);
    assert!(
        late_log
            .lock()
            .unwrap()
            .snapshots
            .last()
            .unwrap()
            .iter()
            .any(|tranche| tranche.flags.contains(TrancheFlags::Scanout))
    );

    // Rotating the output withdraws SCANOUT tranche; restoring Normal brings it back.
    server.configure_output(
        &output,
        OutputConfiguration {
            location: (0, 0).into(),
            size: (800, 600).into(),
            refresh_millihertz: 60_000,
            scale: 1.0,
            transform: Transform::_90,
        },
    );
    client.sync(&mut server);
    assert!(
        log.lock()
            .unwrap()
            .snapshots
            .last()
            .unwrap()
            .iter()
            .all(|tranche| !tranche.flags.contains(TrancheFlags::Scanout))
    );

    server.configure_output(
        &output,
        OutputConfiguration {
            location: (0, 0).into(),
            size: (800, 600).into(),
            refresh_millihertz: 60_000,
            scale: 1.0,
            transform: Transform::Normal,
        },
    );
    client.sync(&mut server);
    assert!(
        log.lock()
            .unwrap()
            .snapshots
            .last()
            .unwrap()
            .iter()
            .any(|tranche| tranche.flags.contains(TrancheFlags::Scanout))
    );

    // Exiting fullscreen reverts feedback back to default sampling-only tranches.
    native.top.unset_fullscreen();
    client.sync(&mut server);
    let serial = *native.events.lock().unwrap().serials.last().unwrap();
    native.xdg.ack_configure(serial);
    native.surface.commit();
    client.sync(&mut server);
    assert!(
        log.lock()
            .unwrap()
            .snapshots
            .last()
            .unwrap()
            .iter()
            .all(|tranche| !tranche.flags.contains(TrancheFlags::Scanout))
    );
}
