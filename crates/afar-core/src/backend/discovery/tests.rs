use std::{
    fs,
    os::unix::net::UnixStream,
    time::{Duration, Instant},
};

use smithay::reexports::calloop::EventLoop;

use super::*;

mod worker;

#[derive(Default)]
struct Observed {
    events: Vec<(DrmOutputEvent, DrmOutputSnapshot)>,
    input: usize,
}

fn observe(source: DrmOutputSource) -> (EventLoop<'static, Observed>, Observed) {
    let event_loop = EventLoop::try_new().unwrap();
    event_loop
        .handle()
        .insert_source(source, |event, snapshot, state: &mut Observed| {
            state.events.push((event, snapshot.clone()));
        })
        .unwrap();
    (event_loop, Observed::default())
}

fn until(
    event_loop: &mut EventLoop<Observed>,
    state: &mut Observed,
    ready: impl Fn(&Observed) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready(state) {
        assert!(Instant::now() < deadline, "output worker did not complete");
        event_loop
            .dispatch(Duration::from_millis(20), state)
            .unwrap();
    }
}

fn connector(id: u32) -> DrmConnector {
    DrmConnector {
        handle: control::from_u32(id).unwrap(),
        name: format!("DP-{id}"),
        interface: connector::Interface::DisplayPort,
        state: connector::State::Connected,
        non_desktop: false,
        physical_size: Some((600, 340)),
        subpixel: connector::SubPixel::Unknown,
        modes: Vec::new(),
        possible_crtcs: vec![control::from_u32(10).unwrap()],
        current_crtc: Some(control::from_u32(10).unwrap()),
    }
}

#[test]
fn connector_changes_distinguish_disconnect_from_disappearance() {
    let first = connector(1);
    let second = connector(2);
    let third = connector(3);
    let mut previous = vec![first.clone(), second.clone()];
    let mut disconnected = first.clone();
    disconnected.state = connector::State::Disconnected;
    disconnected.current_crtc = None;
    let scanned = vec![disconnected.clone(), third.clone()];
    assert_eq!(
        replace(&mut previous, scanned.clone()),
        vec![
            DrmConnectorChange::Removed(second.handle),
            DrmConnectorChange::Changed(disconnected),
            DrmConnectorChange::Added(third.clone()),
        ],
    );
    assert!(replace(&mut previous, scanned).is_empty());
    assert_eq!(
        replace(&mut previous, vec![first.clone(), third]),
        vec![DrmConnectorChange::Changed(first)],
        "reconnecting a present connector must not allocate a second identity",
    );
}

#[test]
#[ignore = "requires AFAR_DRM_PRIMARY_NODE; reads cached metadata without modesetting"]
fn kernel_connector_snapshot_matches_sysfs_and_refreshes_without_duplicate_events() {
    let path =
        std::env::var_os("AFAR_DRM_PRIMARY_NODE").expect("AFAR_DRM_PRIMARY_NODE is required");
    let node = DrmNode::from_path(&path).unwrap();
    assert_eq!(node.ty(), NodeType::Primary);
    let file = fs::File::open(path).unwrap();
    let (probe, source) =
        DrmOutputSource::new(DeviceFd::from(std::os::fd::OwnedFd::from(file))).unwrap();
    let (mut event_loop, mut state) = observe(source);
    until(&mut event_loop, &mut state, |state| state.events.len() == 1);
    assert!(matches!(state.events[0].0, DrmOutputEvent::Updated(_)));
    let outputs = state.events[0].1.clone();
    let card = node.dev_path().unwrap();
    let card = card.file_name().unwrap().to_str().unwrap();
    assert!(
        !outputs.connectors().is_empty(),
        "recorded device must expose KMS connectors"
    );
    for output in outputs.connectors() {
        let sysfs = std::path::Path::new("/sys/class/drm").join(format!("{card}-{}", output.name));
        let status = fs::read_to_string(sysfs.join("status")).unwrap();
        assert_eq!(
            status.trim(),
            match output.state {
                connector::State::Connected => "connected",
                connector::State::Disconnected => "disconnected",
                connector::State::Unknown => "unknown",
            }
        );
        let modes = fs::read_to_string(sysfs.join("modes")).unwrap();
        for mode in &output.modes {
            assert!(
                modes
                    .lines()
                    .any(|name| mode.name().to_bytes() == name.as_bytes())
            );
        }
        if let Some(current) = output.current_crtc {
            assert!(output.possible_crtcs.contains(&current));
        }
        println!(
            "{} {:?}: {} modes, CRTCs {:?}, current {:?}",
            output.name,
            output.state,
            output.modes.len(),
            output.possible_crtcs,
            output.current_crtc
        );
    }
    let requested: Vec<_> = outputs
        .connectors()
        .iter()
        .map(|output| output.handle)
        .collect();
    let plan = outputs.plan_crtcs(&requested, None).unwrap();
    let active: Vec<_> = outputs
        .connectors()
        .iter()
        .filter(|output| output.state == connector::State::Connected && !output.modes.is_empty())
        .collect();
    assert_eq!(
        plan.assignments().len(),
        active.len(),
        "recorded display configuration must fit available CRTCs"
    );
    let mut used = Vec::new();
    for assignment in plan.assignments() {
        let output = active
            .iter()
            .find(|output| output.handle == assignment.connector)
            .unwrap();
        assert!(output.possible_crtcs.contains(&assignment.crtc));
        assert!(!used.contains(&assignment.crtc));
        used.push(assignment.crtc);
    }
    if active.len() == 1
        && let Some(current) = active[0].current_crtc
    {
        assert_eq!(
            plan.assignments()[0].crtc,
            current,
            "single active output must retain its kernel CRTC"
        );
    }
    assert_eq!(plan.unavailable().len(), requested.len() - active.len());
    assert!(probe.request(DrmProbeKind::Cached));
    until(&mut event_loop, &mut state, |state| state.events.len() == 2);
    assert!(matches!(&state.events[1].0, DrmOutputEvent::Updated(changes) if changes.is_empty()));
    let refreshed = state.events[1]
        .1
        .plan_crtcs(&requested, Some(&plan))
        .unwrap();
    assert_eq!(refreshed.assignments(), plan.assignments());
    probe.stop();
    until(&mut event_loop, &mut state, |state| state.events.len() == 3);
    assert!(matches!(state.events[2].0, DrmOutputEvent::Stopped));

    // Use an actual driver mode list to cover the connected/empty-EDID to
    // connected/populated-EDID transition without fabricating mode timings.
    if let Some(populated) = outputs
        .connectors()
        .iter()
        .find(|output| !output.modes.is_empty())
    {
        let mut empty = populated.clone();
        empty.modes.clear();
        let mut previous = vec![empty];
        assert_eq!(
            replace(&mut previous, vec![populated.clone()]),
            vec![DrmConnectorChange::Changed(populated.clone())]
        );
    }
}

#[test]
fn internal_connector_classification_matches_embedded_panels() {
    for (interface, expected) in [
        (connector::Interface::EmbeddedDisplayPort, true),
        (connector::Interface::LVDS, true),
        (connector::Interface::DSI, true),
        (connector::Interface::DisplayPort, false),
        (connector::Interface::HDMIA, false),
        (connector::Interface::VGA, false),
        (connector::Interface::Virtual, false),
    ] {
        let mut item = connector(1);
        item.interface = interface;
        assert_eq!(item.is_internal(), expected, "unexpected classification for {interface:?}");
    }
}
