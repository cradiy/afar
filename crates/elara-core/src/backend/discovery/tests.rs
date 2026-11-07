use std::{fs, os::unix::net::UnixStream};

use super::*;

fn connector(id: u32) -> DrmConnector {
    DrmConnector {
        handle: control::from_u32(id).unwrap(),
        name: format!("DP-{id}"),
        state: connector::State::Connected,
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
fn failed_query_keeps_live_outputs_and_the_device_descriptor() {
    let first = connector(1);
    let (device, mut observer) = UnixStream::pair().unwrap();
    observer.set_nonblocking(true).unwrap();
    // A failed ioctl exercises the revoked-device path without opening KMS.
    let mut output = DrmOutputDevice {
        device: QueryDevice(DeviceFd::from(std::os::fd::OwnedFd::from(device))),
        node: DrmNode::from_dev_id(rustix::fs::makedev(226, 0)).unwrap(),
        connectors: vec![first.clone()],
    };
    assert!(matches!(
        output.refresh(),
        Err(DrmOutputError::Resources(_))
    ));
    assert_eq!(output.connectors(), &[first]);
    use std::io::Read;
    assert_eq!(
        observer.read(&mut [0]).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    drop(output);
    assert_eq!(observer.read(&mut [0]).unwrap(), 0);
}

#[test]
#[ignore = "requires ELARA_DRM_PRIMARY_NODE; reads cached metadata without modesetting"]
fn kernel_connector_snapshot_matches_sysfs_and_refreshes_without_duplicate_events() {
    let path =
        std::env::var_os("ELARA_DRM_PRIMARY_NODE").expect("ELARA_DRM_PRIMARY_NODE is required");
    let node = DrmNode::from_path(&path).unwrap();
    assert_eq!(node.ty(), NodeType::Primary);
    let file = fs::File::open(path).unwrap();
    let mut outputs =
        DrmOutputDevice::new(DeviceFd::from(std::os::fd::OwnedFd::from(file))).unwrap();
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
    assert!(outputs.refresh().unwrap().is_empty());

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
