use std::sync::{Arc, Mutex};

use wayland_client::protocol::{wl_output, wl_registry};
use wayland_protocols::wp::color_management::v1::client::{
    wp_color_management_output_v1::{self as cm_output, WpColorManagementOutputV1},
    wp_color_management_surface_feedback_v1::{
        self as cm_feedback, WpColorManagementSurfaceFeedbackV1,
    },
    wp_color_management_surface_v1::{self as cm_surface, WpColorManagementSurfaceV1},
    wp_color_manager_v1::{
        self as manager, Feature, Primaries, RenderIntent, TransferFunction, WpColorManagerV1,
    },
    wp_image_description_creator_icc_v1::WpImageDescriptionCreatorIccV1,
    wp_image_description_creator_params_v1::{
        self as params_creator, WpImageDescriptionCreatorParamsV1,
    },
    wp_image_description_info_v1::{self as info, WpImageDescriptionInfoV1},
    wp_image_description_v1::{self as image_desc, Cause, WpImageDescriptionV1},
};

use super::*;
use crate::wayland::color_management::{ImageDescriptionSpec, surface_color_management};

#[derive(Default)]
struct ColorMgmtRegistry {
    bind_version: u32,
    advertised_version: Option<u32>,
    manager: Option<WpColorManagerV1>,
    output: Option<wl_output::WlOutput>,
    intents: Vec<RenderIntent>,
    features: Vec<Feature>,
    tfs: Vec<TransferFunction>,
    primaries: Vec<Primaries>,
    done: usize,
}

type SharedColorMgmt = Arc<Mutex<ColorMgmtRegistry>>;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct DescOutcome {
    ready_v1: Option<u32>,
    ready_v2: Option<u64>,
    failed: Option<Cause>,
}

type SharedDescOutcome = Arc<Mutex<DescOutcome>>;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct DescInfo {
    primaries: Option<[(i32, i32); 4]>,
    primaries_named: Option<Primaries>,
    tf_named: Option<TransferFunction>,
    tf_power: Option<u32>,
    luminances: Option<(u32, u32, u32)>,
    target_primaries: Option<[(i32, i32); 4]>,
    target_luminance: Option<(u32, u32)>,
    done: usize,
}

type SharedDescInfo = Arc<Mutex<DescInfo>>;

delegate_noop!(Probe: WpColorManagementSurfaceV1);
delegate_noop!(Probe: WpImageDescriptionCreatorIccV1);
delegate_noop!(Probe: WpImageDescriptionCreatorParamsV1);

struct CmOutputSink;

impl Dispatch<WpColorManagementOutputV1, CmOutputSink> for Probe {
    fn event(
        _: &mut Self,
        _: &WpColorManagementOutputV1,
        _: cm_output::Event,
        _: &CmOutputSink,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

struct CmFeedbackSink;

impl Dispatch<WpColorManagementSurfaceFeedbackV1, CmFeedbackSink> for Probe {
    fn event(
        _: &mut Self,
        _: &WpColorManagementSurfaceFeedbackV1,
        _: cm_feedback::Event,
        _: &CmFeedbackSink,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_registry::WlRegistry, SharedColorMgmt> for Probe {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        data: &SharedColorMgmt,
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            let mut reg = data.lock().unwrap();
            match interface.as_str() {
                "wp_color_manager_v1" => {
                    reg.advertised_version = Some(version);
                    let bind_ver = reg.bind_version.min(version);
                    reg.manager = Some(registry.bind(name, bind_ver, queue, data.clone()));
                }
                "wl_output" if reg.output.is_none() => {
                    reg.output = Some(registry.bind(name, version.min(4), queue, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WpColorManagerV1, SharedColorMgmt> for Probe {
    fn event(
        _: &mut Self,
        _: &WpColorManagerV1,
        event: manager::Event,
        data: &SharedColorMgmt,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut reg = data.lock().unwrap();
        match event {
            manager::Event::SupportedIntent { render_intent } => {
                reg.intents.push(render_intent.into_result().unwrap());
            }
            manager::Event::SupportedFeature { feature } => {
                reg.features.push(feature.into_result().unwrap());
            }
            manager::Event::SupportedTfNamed { tf } => {
                reg.tfs.push(tf.into_result().unwrap());
            }
            manager::Event::SupportedPrimariesNamed { primaries } => {
                reg.primaries.push(primaries.into_result().unwrap());
            }
            manager::Event::Done => {
                reg.done += 1;
            }
            _ => {}
        }
    }
}

impl Dispatch<WpImageDescriptionV1, SharedDescOutcome> for Probe {
    fn event(
        _: &mut Self,
        _: &WpImageDescriptionV1,
        event: image_desc::Event,
        data: &SharedDescOutcome,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut out = data.lock().unwrap();
        match event {
            image_desc::Event::Ready { identity } => out.ready_v1 = Some(identity),
            image_desc::Event::Ready2 {
                identity_hi,
                identity_lo,
            } => out.ready_v2 = Some((u64::from(identity_hi) << 32) | u64::from(identity_lo)),
            image_desc::Event::Failed { cause, .. } => {
                out.failed = Some(cause.into_result().unwrap());
            }
            _ => {}
        }
    }
}

impl Dispatch<WpImageDescriptionInfoV1, SharedDescInfo> for Probe {
    fn event(
        _: &mut Self,
        _: &WpImageDescriptionInfoV1,
        event: info::Event,
        data: &SharedDescInfo,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut out = data.lock().unwrap();
        match event {
            info::Event::Primaries {
                r_x,
                r_y,
                g_x,
                g_y,
                b_x,
                b_y,
                w_x,
                w_y,
            } => {
                out.primaries = Some([(r_x, r_y), (g_x, g_y), (b_x, b_y), (w_x, w_y)]);
            }
            info::Event::PrimariesNamed { primaries } => {
                out.primaries_named = Some(primaries.into_result().unwrap());
            }
            info::Event::TfNamed { tf } => {
                out.tf_named = Some(tf.into_result().unwrap());
            }
            info::Event::TfPower { eexp } => {
                out.tf_power = Some(eexp);
            }
            info::Event::Luminances {
                min_lum,
                max_lum,
                reference_lum,
            } => {
                out.luminances = Some((min_lum, max_lum, reference_lum));
            }
            info::Event::TargetPrimaries {
                r_x,
                r_y,
                g_x,
                g_y,
                b_x,
                b_y,
                w_x,
                w_y,
            } => {
                out.target_primaries = Some([(r_x, r_y), (g_x, g_y), (b_x, b_y), (w_x, w_y)]);
            }
            info::Event::TargetLuminance { min_lum, max_lum } => {
                out.target_luminance = Some((min_lum, max_lum));
            }
            info::Event::Done => {
                out.done += 1;
            }
            _ => {}
        }
    }
}

fn create_surface(client: &TestClient) -> wayland_client::protocol::wl_surface::WlSurface {
    client
        .probe
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&client.queue.handle(), ())
}

fn bind_color_mgmt(
    client: &mut TestClient,
    server: &mut WaylandServer,
    version: u32,
) -> SharedColorMgmt {
    let shared = Arc::new(Mutex::new(ColorMgmtRegistry {
        bind_version: version,
        ..ColorMgmtRegistry::default()
    }));
    let _registry = client
        .connection
        .display()
        .get_registry(&client.queue.handle(), shared.clone());
    client.sync(server);
    client.sync(server);
    shared
}

fn expect_protocol_error(
    client: &mut TestClient,
    server: &mut WaylandServer,
    expected_interface: &str,
    expected_code: u32,
) {
    client.connection.flush().unwrap();
    server.dispatch().unwrap();
    let read = client.queue.prepare_read().unwrap();
    let fd = read.connection_fd();
    assert_eq!(
        poll(
            &mut [PollFd::new(&fd, PollFlags::IN)],
            Some(&Timespec::try_from(Duration::from_secs(2)).unwrap())
        )
        .unwrap(),
        1
    );
    assert!(read.read().is_err());
    let err = client
        .connection
        .protocol_error()
        .expect("expected protocol error");
    assert_eq!(err.object_interface, expected_interface);
    assert_eq!(err.code, expected_code);
}

fn expect_destroyed_creator_error(
    client: &mut TestClient,
    server: &mut WaylandServer,
    expected_code: u32,
) {
    // `create` is a destructor request, so wayland-client drops the proxy entry
    // locally before the server's wl_display.error arrives (yielding empty interface).
    expect_protocol_error(client, server, "", expected_code);
}

#[test]
fn color_management_advertises_srgb_subset_delivers_info_and_double_buffers_surface() {
    let mut server = WaylandServer::new().unwrap();
    mode::output(&mut server, (64, 64), 1., (0, 0));
    let output_id = server.output_identity().unwrap();

    let mut client = TestClient::connect(&mut server);
    let shared = bind_color_mgmt(&mut client, &mut server, 2);
    let (mgr, output) = {
        let reg = shared.lock().unwrap();
        assert_eq!(reg.advertised_version, Some(2));
        assert_eq!(reg.intents, [RenderIntent::Perceptual]);
        assert_eq!(reg.features, [Feature::Parametric]);
        assert_eq!(reg.tfs, [TransferFunction::Gamma22]);
        assert_eq!(reg.primaries, [Primaries::Srgb]);
        assert_eq!(reg.done, 1);
        (reg.manager.clone().unwrap(), reg.output.clone().unwrap())
    };

    // Output image description returns canonical sRGB via ready2 and complete info.
    let cm_out = mgr.get_output(&output, &client.queue.handle(), CmOutputSink);
    let out_desc_state = SharedDescOutcome::default();
    let out_desc = cm_out.get_image_description(&client.queue.handle(), out_desc_state.clone());
    client.sync(&mut server);
    assert_eq!(
        *out_desc_state.lock().unwrap(),
        DescOutcome {
            ready_v1: None,
            ready_v2: Some(1),
            failed: None,
        }
    );

    let info_state = SharedDescInfo::default();
    let _info = out_desc.get_information(&client.queue.handle(), info_state.clone());
    client.sync(&mut server);
    let expected_primaries = [
        (640_000, 330_000),
        (300_000, 600_000),
        (150_000, 60_000),
        (312_700, 329_000),
    ];
    assert_eq!(
        *info_state.lock().unwrap(),
        DescInfo {
            primaries: Some(expected_primaries),
            primaries_named: Some(Primaries::Srgb),
            tf_named: Some(TransferFunction::Gamma22),
            tf_power: Some(22_000),
            luminances: Some((2_000, 80, 80)),
            target_primaries: Some(expected_primaries),
            target_luminance: Some((2_000, 80)),
            done: 1,
        }
    );

    // Destroying the wl_output proxy does not make wp_color_management_output_v1 inert.
    output.release();
    client.sync(&mut server);
    let after_release_state = SharedDescOutcome::default();
    let _after_release =
        cm_out.get_image_description(&client.queue.handle(), after_release_state.clone());
    client.sync(&mut server);
    assert_eq!(after_release_state.lock().unwrap().ready_v2, Some(1));

    // Surface feedback returns canonical sRGB for both get_preferred and get_preferred_parametric.
    let surface = create_surface(&client);
    let feedback = mgr.get_surface_feedback(&surface, &client.queue.handle(), CmFeedbackSink);
    let pref_state = SharedDescOutcome::default();
    let pref = feedback.get_preferred(&client.queue.handle(), pref_state.clone());
    let pref_param_state = SharedDescOutcome::default();
    let _pref_param =
        feedback.get_preferred_parametric(&client.queue.handle(), pref_param_state.clone());
    client.sync(&mut server);
    assert_eq!(pref_state.lock().unwrap().ready_v2, Some(1));
    assert_eq!(pref_param_state.lock().unwrap().ready_v2, Some(1));
    let pref_info_state = SharedDescInfo::default();
    let _pref_info = pref.get_information(&client.queue.handle(), pref_info_state.clone());
    client.sync(&mut server);
    assert_eq!(pref_info_state.lock().unwrap().done, 1);

    // Parametric creator deduplicates canonical sRGB (id=1), assigns stable unique IDs for
    // distinct SDR light-level metadata, and gracefully fails out-of-range HDR values in v2.
    let creator_canon = mgr.create_parametric_creator(&client.queue.handle(), ());
    creator_canon.set_primaries_named(Primaries::Srgb);
    creator_canon.set_tf_named(TransferFunction::Gamma22);
    let canon_state = SharedDescOutcome::default();
    let canon_desc = creator_canon.create(&client.queue.handle(), canon_state.clone());

    let creator_sdr_a = mgr.create_parametric_creator(&client.queue.handle(), ());
    creator_sdr_a.set_primaries_named(Primaries::Srgb);
    creator_sdr_a.set_tf_named(TransferFunction::Gamma22);
    creator_sdr_a.set_max_cll(60);
    creator_sdr_a.set_max_fall(40);
    let sdr_a_state = SharedDescOutcome::default();
    let sdr_a = creator_sdr_a.create(&client.queue.handle(), sdr_a_state.clone());

    let creator_sdr_b = mgr.create_parametric_creator(&client.queue.handle(), ());
    creator_sdr_b.set_primaries_named(Primaries::Srgb);
    creator_sdr_b.set_tf_named(TransferFunction::Gamma22);
    creator_sdr_b.set_max_cll(60);
    creator_sdr_b.set_max_fall(40);
    let sdr_b_state = SharedDescOutcome::default();
    let _sdr_b = creator_sdr_b.create(&client.queue.handle(), sdr_b_state.clone());

    let creator_hdr = mgr.create_parametric_creator(&client.queue.handle(), ());
    creator_hdr.set_primaries_named(Primaries::Srgb);
    creator_hdr.set_tf_named(TransferFunction::Gamma22);
    creator_hdr.set_max_cll(1000);
    let hdr_state = SharedDescOutcome::default();
    let _hdr_desc = creator_hdr.create(&client.queue.handle(), hdr_state.clone());

    client.sync(&mut server);
    assert_eq!(canon_state.lock().unwrap().ready_v2, Some(1));
    let sdr_id = sdr_a_state.lock().unwrap().ready_v2.unwrap();
    assert_ne!(sdr_id, 1);
    assert_eq!(sdr_b_state.lock().unwrap().ready_v2, Some(sdr_id));
    assert_eq!(hdr_state.lock().unwrap().failed, Some(Cause::Unsupported));

    // Double-buffered surface state with copy semantics: destroying desc before commit keeps state.
    let cm_surf = mgr.get_surface(&surface, &client.queue.handle(), ());
    cm_surf.set_image_description(&sdr_a, RenderIntent::Perceptual);
    sdr_a.destroy();
    client.sync(&mut server);
    let srv_surface = server.state.surfaces.values().next().unwrap().clone();
    assert_eq!(surface_color_management(&srv_surface).image_description, None);

    surface.commit();
    client.sync(&mut server);
    assert_eq!(
        surface_color_management(&srv_surface).image_description,
        Some((
            ImageDescriptionSpec {
                primaries: smithay::reexports::wayland_protocols::wp::color_management::v1::server::wp_color_manager_v1::Primaries::Srgb,
                tf: smithay::reexports::wayland_protocols::wp::color_management::v1::server::wp_color_manager_v1::TransferFunction::Gamma22,
                max_cll: Some(60),
                max_fall: Some(40),
            },
            smithay::reexports::wayland_protocols::wp::color_management::v1::server::wp_color_manager_v1::RenderIntent::Perceptual,
        ))
    );

    // unset_image_description and destroy are double-buffered; rebinding after destroy succeeds.
    cm_surf.unset_image_description();
    client.sync(&mut server);
    assert!(
        surface_color_management(&srv_surface)
            .image_description
            .is_some()
    );
    surface.commit();
    client.sync(&mut server);
    assert_eq!(surface_color_management(&srv_surface).image_description, None);

    cm_surf.set_image_description(&canon_desc, RenderIntent::Perceptual);
    surface.commit();
    client.sync(&mut server);
    assert!(
        surface_color_management(&srv_surface)
            .image_description
            .is_some()
    );

    cm_surf.destroy();
    client.sync(&mut server);
    assert!(
        surface_color_management(&srv_surface)
            .image_description
            .is_some()
    );
    surface.commit();
    client.sync(&mut server);
    assert_eq!(surface_color_management(&srv_surface).image_description, None);

    let rebound = mgr.get_surface(&surface, &client.queue.handle(), ());
    rebound.set_image_description(&canon_desc, RenderIntent::Perceptual);
    surface.commit();
    client.sync(&mut server);
    assert!(
        surface_color_management(&srv_surface)
            .image_description
            .is_some()
    );

    // A version-1 client receives 32-bit ready(1), not ready2.
    let mut v1_client = TestClient::connect(&mut server);
    let v1_reg = bind_color_mgmt(&mut v1_client, &mut server, 1);
    let v1_mgr = v1_reg.lock().unwrap().manager.clone().unwrap();
    let v1_out = v1_reg.lock().unwrap().output.clone().unwrap();
    let v1_cm_out = v1_mgr.get_output(&v1_out, &v1_client.queue.handle(), CmOutputSink);
    let v1_desc_state = SharedDescOutcome::default();
    let _v1_desc = v1_cm_out.get_image_description(&v1_client.queue.handle(), v1_desc_state.clone());
    v1_client.sync(&mut server);
    assert_eq!(
        *v1_desc_state.lock().unwrap(),
        DescOutcome {
            ready_v1: Some(1),
            ready_v2: None,
            failed: None,
        }
    );

    // Removing the output global makes wp_color_management_output_v1 inert -> failed(no_output).
    assert!(server.remove_output(&output_id));
    let removed_state = SharedDescOutcome::default();
    let _removed_desc =
        cm_out.get_image_description(&client.queue.handle(), removed_state.clone());
    client.sync(&mut server);
    assert_eq!(removed_state.lock().unwrap().failed, Some(Cause::NoOutput));
}

#[test]
fn color_management_enforces_protocol_errors_without_affecting_other_clients() {
    let mut server = WaylandServer::new().unwrap();
    mode::output(&mut server, (64, 64), 1., (0, 0));

    let mut healthy = TestClient::connect(&mut server);
    let healthy_reg = bind_color_mgmt(&mut healthy, &mut server, 2);
    let healthy_mgr = healthy_reg.lock().unwrap().manager.clone().unwrap();
    let healthy_surf = create_surface(&healthy);
    let healthy_fb =
        healthy_mgr.get_surface_feedback(&healthy_surf, &healthy.queue.handle(), CmFeedbackSink);
    let healthy_desc_state = SharedDescOutcome::default();
    let healthy_desc =
        healthy_fb.get_preferred(&healthy.queue.handle(), healthy_desc_state.clone());
    healthy.sync(&mut server);
    let healthy_cm = healthy_mgr.get_surface(&healthy_surf, &healthy.queue.handle(), ());
    healthy_cm.set_image_description(&healthy_desc, RenderIntent::Perceptual);
    healthy_surf.commit();
    healthy.sync(&mut server);

    // 1. surface_exists on duplicate get_surface
    {
        let mut bad = TestClient::connect(&mut server);
        let mgr = bind_color_mgmt(&mut bad, &mut server, 2)
            .lock()
            .unwrap()
            .manager
            .clone()
            .unwrap();
        let surf = create_surface(&bad);
        let _a = mgr.get_surface(&surf, &bad.queue.handle(), ());
        let _b = mgr.get_surface(&surf, &bad.queue.handle(), ());
        expect_protocol_error(
            &mut bad,
            &mut server,
            "wp_color_manager_v1",
            manager::Error::SurfaceExists as u32,
        );
    }

    // 2. unsupported_feature on create_icc_creator and create_windows_scrgb
    {
        let mut bad = TestClient::connect(&mut server);
        let mgr = bind_color_mgmt(&mut bad, &mut server, 2)
            .lock()
            .unwrap()
            .manager
            .clone()
            .unwrap();
        let _icc = mgr.create_icc_creator(&bad.queue.handle(), ());
        expect_protocol_error(
            &mut bad,
            &mut server,
            "wp_color_manager_v1",
            manager::Error::UnsupportedFeature as u32,
        );
    }
    {
        let mut bad = TestClient::connect(&mut server);
        let mgr = bind_color_mgmt(&mut bad, &mut server, 2)
            .lock()
            .unwrap()
            .manager
            .clone()
            .unwrap();
        let _scrgb = mgr.create_windows_scrgb(&bad.queue.handle(), SharedDescOutcome::default());
        expect_protocol_error(
            &mut bad,
            &mut server,
            "wp_color_manager_v1",
            manager::Error::UnsupportedFeature as u32,
        );
    }

    // 3. surface inert error after wl_surface.destroy()
    {
        let mut bad = TestClient::connect(&mut server);
        let mgr = bind_color_mgmt(&mut bad, &mut server, 2)
            .lock()
            .unwrap()
            .manager
            .clone()
            .unwrap();
        let surf = create_surface(&bad);
        let cm = mgr.get_surface(&surf, &bad.queue.handle(), ());
        surf.destroy();
        cm.unset_image_description();
        expect_protocol_error(
            &mut bad,
            &mut server,
            "wp_color_management_surface_v1",
            cm_surface::Error::Inert as u32,
        );
    }

    // 4. feedback inert error after wl_surface.destroy()
    {
        let mut bad = TestClient::connect(&mut server);
        let mgr = bind_color_mgmt(&mut bad, &mut server, 2)
            .lock()
            .unwrap()
            .manager
            .clone()
            .unwrap();
        let surf = create_surface(&bad);
        let fb = mgr.get_surface_feedback(&surf, &bad.queue.handle(), CmFeedbackSink);
        surf.destroy();
        let _desc = fb.get_preferred(&bad.queue.handle(), SharedDescOutcome::default());
        expect_protocol_error(
            &mut bad,
            &mut server,
            "wp_color_management_surface_feedback_v1",
            cm_feedback::Error::Inert as u32,
        );
    }

    // 5. render_intent error on unadvertised Relative intent
    {
        let mut bad = TestClient::connect(&mut server);
        let mgr = bind_color_mgmt(&mut bad, &mut server, 2)
            .lock()
            .unwrap()
            .manager
            .clone()
            .unwrap();
        let surf = create_surface(&bad);
        let fb = mgr.get_surface_feedback(&surf, &bad.queue.handle(), CmFeedbackSink);
        let desc = fb.get_preferred(&bad.queue.handle(), SharedDescOutcome::default());
        bad.sync(&mut server);
        let cm = mgr.get_surface(&surf, &bad.queue.handle(), ());
        cm.set_image_description(&desc, RenderIntent::Relative);
        expect_protocol_error(
            &mut bad,
            &mut server,
            "wp_color_management_surface_v1",
            cm_surface::Error::RenderIntent as u32,
        );
    }

    // 6. image_description error when setting a failed (not ready) description
    {
        let mut bad = TestClient::connect(&mut server);
        let mgr = bind_color_mgmt(&mut bad, &mut server, 2)
            .lock()
            .unwrap()
            .manager
            .clone()
            .unwrap();
        let creator = mgr.create_parametric_creator(&bad.queue.handle(), ());
        creator.set_primaries_named(Primaries::Srgb);
        creator.set_tf_named(TransferFunction::Gamma22);
        creator.set_max_cll(1000);
        let failed_state = SharedDescOutcome::default();
        let failed_desc = creator.create(&bad.queue.handle(), failed_state.clone());
        bad.sync(&mut server);
        assert_eq!(failed_state.lock().unwrap().failed, Some(Cause::Unsupported));

        let surf = create_surface(&bad);
        let cm = mgr.get_surface(&surf, &bad.queue.handle(), ());
        cm.set_image_description(&failed_desc, RenderIntent::Perceptual);
        expect_protocol_error(
            &mut bad,
            &mut server,
            "wp_color_management_surface_v1",
            cm_surface::Error::ImageDescription as u32,
        );
    }

    // 7. no_information error on client-created parametric image description
    {
        let mut bad = TestClient::connect(&mut server);
        let mgr = bind_color_mgmt(&mut bad, &mut server, 2)
            .lock()
            .unwrap()
            .manager
            .clone()
            .unwrap();
        let creator = mgr.create_parametric_creator(&bad.queue.handle(), ());
        creator.set_primaries_named(Primaries::Srgb);
        creator.set_tf_named(TransferFunction::Gamma22);
        let desc = creator.create(&bad.queue.handle(), SharedDescOutcome::default());
        bad.sync(&mut server);
        let _info = desc.get_information(&bad.queue.handle(), SharedDescInfo::default());
        expect_protocol_error(
            &mut bad,
            &mut server,
            "wp_image_description_v1",
            image_desc::Error::NoInformation as u32,
        );
    }

    // 8. not_ready error on get_information of a failed image description
    {
        let mut bad = TestClient::connect(&mut server);
        let mgr = bind_color_mgmt(&mut bad, &mut server, 2)
            .lock()
            .unwrap()
            .manager
            .clone()
            .unwrap();
        let creator = mgr.create_parametric_creator(&bad.queue.handle(), ());
        creator.set_primaries_named(Primaries::Srgb);
        creator.set_tf_named(TransferFunction::Gamma22);
        creator.set_max_cll(1000);
        let failed_desc = creator.create(&bad.queue.handle(), SharedDescOutcome::default());
        bad.sync(&mut server);
        let _info = failed_desc.get_information(&bad.queue.handle(), SharedDescInfo::default());
        expect_protocol_error(
            &mut bad,
            &mut server,
            "wp_image_description_v1",
            image_desc::Error::NotReady as u32,
        );
    }

    // 9. parametric creator errors: incomplete_set, already_set, invalid_tf,
    //    invalid_primaries_named, unsupported_feature, invalid_luminance (v2 & v1)
    {
        let mut bad = TestClient::connect(&mut server);
        let mgr = bind_color_mgmt(&mut bad, &mut server, 2)
            .lock()
            .unwrap()
            .manager
            .clone()
            .unwrap();
        let creator = mgr.create_parametric_creator(&bad.queue.handle(), ());
        creator.set_tf_named(TransferFunction::Gamma22);
        let _desc = creator.create(&bad.queue.handle(), SharedDescOutcome::default());
        expect_destroyed_creator_error(
            &mut bad,
            &mut server,
            params_creator::Error::IncompleteSet as u32,
        );
    }
    {
        let mut bad = TestClient::connect(&mut server);
        let mgr = bind_color_mgmt(&mut bad, &mut server, 2)
            .lock()
            .unwrap()
            .manager
            .clone()
            .unwrap();
        let creator = mgr.create_parametric_creator(&bad.queue.handle(), ());
        creator.set_tf_named(TransferFunction::Gamma22);
        creator.set_tf_named(TransferFunction::Gamma22);
        expect_protocol_error(
            &mut bad,
            &mut server,
            "wp_image_description_creator_params_v1",
            params_creator::Error::AlreadySet as u32,
        );
    }
    {
        let mut bad = TestClient::connect(&mut server);
        let mgr = bind_color_mgmt(&mut bad, &mut server, 2)
            .lock()
            .unwrap()
            .manager
            .clone()
            .unwrap();
        let creator = mgr.create_parametric_creator(&bad.queue.handle(), ());
        creator.set_tf_named(TransferFunction::St2084Pq);
        expect_protocol_error(
            &mut bad,
            &mut server,
            "wp_image_description_creator_params_v1",
            params_creator::Error::InvalidTf as u32,
        );
    }
    {
        let mut bad = TestClient::connect(&mut server);
        let mgr = bind_color_mgmt(&mut bad, &mut server, 2)
            .lock()
            .unwrap()
            .manager
            .clone()
            .unwrap();
        let creator = mgr.create_parametric_creator(&bad.queue.handle(), ());
        creator.set_primaries_named(Primaries::Bt2020);
        expect_protocol_error(
            &mut bad,
            &mut server,
            "wp_image_description_creator_params_v1",
            params_creator::Error::InvalidPrimariesNamed as u32,
        );
    }
    {
        let mut bad = TestClient::connect(&mut server);
        let mgr = bind_color_mgmt(&mut bad, &mut server, 2)
            .lock()
            .unwrap()
            .manager
            .clone()
            .unwrap();
        let creator = mgr.create_parametric_creator(&bad.queue.handle(), ());
        creator.set_luminances(2_000, 80, 80);
        expect_protocol_error(
            &mut bad,
            &mut server,
            "wp_image_description_creator_params_v1",
            params_creator::Error::UnsupportedFeature as u32,
        );
    }
    {
        let mut bad = TestClient::connect(&mut server);
        let mgr = bind_color_mgmt(&mut bad, &mut server, 2)
            .lock()
            .unwrap()
            .manager
            .clone()
            .unwrap();
        let creator = mgr.create_parametric_creator(&bad.queue.handle(), ());
        creator.set_primaries_named(Primaries::Srgb);
        creator.set_tf_named(TransferFunction::Gamma22);
        creator.set_max_cll(40);
        creator.set_max_fall(60);
        let _desc = creator.create(&bad.queue.handle(), SharedDescOutcome::default());
        expect_destroyed_creator_error(
            &mut bad,
            &mut server,
            params_creator::Error::InvalidLuminance as u32,
        );
    }
    {
        // Version 1 enforces max_cll <= mastering max L as a protocol error.
        let mut bad = TestClient::connect(&mut server);
        let mgr = bind_color_mgmt(&mut bad, &mut server, 1)
            .lock()
            .unwrap()
            .manager
            .clone()
            .unwrap();
        let creator = mgr.create_parametric_creator(&bad.queue.handle(), ());
        creator.set_primaries_named(Primaries::Srgb);
        creator.set_tf_named(TransferFunction::Gamma22);
        creator.set_max_cll(1000);
        let _desc = creator.create(&bad.queue.handle(), SharedDescOutcome::default());
        expect_destroyed_creator_error(
            &mut bad,
            &mut server,
            params_creator::Error::InvalidLuminance as u32,
        );
    }

    // Healthy client remains unaffected.
    healthy.sync(&mut server);
    assert!(healthy.connection.protocol_error().is_none());
}
