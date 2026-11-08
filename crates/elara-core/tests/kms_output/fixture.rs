use super::*;
use smithay::reexports::calloop::RegistrationToken;

pub(super) struct GbmHarness {
    pub control: Control,
    pub kms: Dispatcher<'static, KmsSource<GbmFrame>, Observed>,
    pub event_loop: EventLoop<'static, Observed>,
    pub observed: Observed,
    pub probe: DrmProbe,
    pub id: elara_core::backend::KmsOutputId,
    pub registration: RegistrationToken,
}

impl GbmHarness {
    pub fn new() -> Self {
        let path = std::env::var_os("ELARA_KMS_TEST_DEVICE").expect(
            "ELARA_KMS_TEST_DEVICE must name an isolated or explicitly authorized KMS node",
        );
        let control = Control(DeviceFd::from(OwnedFd::from(
            OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
                .unwrap(),
        )));
        assert_eq!(
            DrmNode::from_file(&control).unwrap().ty(),
            NodeType::Primary
        );
        let (probe, discovery) = DrmOutputSource::new(control.0.clone()).unwrap();
        let kms = Dispatcher::new(
            KmsSource::<GbmFrame>::new(control.0.clone(), probe.clone()).unwrap(),
            |event, _, observed: &mut Observed| observed.events.push_back(event),
        );
        let mut event_loop = EventLoop::<Observed>::try_new().unwrap();
        let registration = event_loop
            .handle()
            .register_dispatcher(kms.clone())
            .unwrap();
        event_loop
            .handle()
            .insert_source(discovery, |event, snapshot, observed| match event {
                DrmOutputEvent::Updated(_) => observed.snapshots.push(snapshot.clone()),
                DrmOutputEvent::Stopped => observed.stopped = true,
                event => panic!("discovery failed: {event:?}"),
            })
            .unwrap();
        probe.request(DrmProbeKind::Refresh);
        let mut observed = Observed::default();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !observed.snapshots.last().is_some_and(|snapshot| {
            snapshot.connectors().iter().any(|connector| {
                connector.state == connector::State::Connected && !connector.modes.is_empty()
            })
        }) {
            assert!(
                Instant::now() < deadline,
                "test device has no connected mode"
            );
            event_loop
                .dispatch(Duration::from_millis(20), &mut observed)
                .unwrap();
        }
        let snapshot = observed.snapshots.last().unwrap();
        let connector = snapshot
            .connectors()
            .iter()
            .find(|connector| {
                connector.state == connector::State::Connected && !connector.modes.is_empty()
            })
            .unwrap();
        let mode = *connector
            .modes
            .iter()
            .find(|mode| mode.mode_type().contains(ModeTypeFlags::PREFERRED))
            .unwrap_or(&connector.modes[0]);
        let plan = snapshot.plan_crtcs(&[connector.handle], None).unwrap();
        let id = kms
            .as_source_mut()
            .device_mut()
            .create_output(snapshot, &plan, connector.handle, mode)
            .unwrap();
        Self {
            control,
            kms,
            event_loop,
            observed,
            probe,
            id,
            registration,
        }
    }
}
