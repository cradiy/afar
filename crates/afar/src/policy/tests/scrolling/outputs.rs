use super::*;
use crate::policy::layout::{Arrangement, LayoutOperation, Progress};
use smithay::output::WeakOutput;

fn second_configuration() -> OutputConfiguration {
    OutputConfiguration {
        size: (1600, 1000).into(),
        scale: 2.,
        location: (1200, 100).into(),
        refresh_millihertz: 144_000,
    }
}

fn second(server: &mut WaylandServer) -> WeakOutput {
    assert!(server.publish_output(
        OutputDescription {
            name: "DP-1".into(),
            ..OutputDescription::nested()
        },
        second_configuration(),
    ));
    server
        .outputs()
        .find(|(output, _)| output.name() == "DP-1")
        .unwrap()
        .0
        .downgrade()
}

struct Desktop {
    server: WaylandServer,
    client: Client,
    arrangement: Arrangement,
    layout: crate::config::Layout,
    first: WeakOutput,
    second: WeakOutput,
    left: [Native; 3],
    right: [Native; 3],
}

impl Desktop {
    fn new() -> Self {
        let mut server = WaylandServer::new().unwrap();
        output(&mut server, (1000, 600), 1.);
        let first = server.output_identity().unwrap();
        let mut client = Client::new(&mut server);
        let left = std::array::from_fn(|_| {
            let window = client.window(&mut server, (100, 80));
            assert!(server.place_window(&window.id, (0, 0).into()));
            window
        });
        assert!(server.set_keyboard_focus(Some(&left[2].id)));
        let mut arrangement = Arrangement::default();
        let layout = unpadded_settings().layout;
        assert!(matches!(
            arrangement.apply(&mut server, layout),
            Progress::Applied
        ));
        settle(&mut client, &mut server, &left.iter().collect::<Vec<_>>());
        let second = second(&mut server);
        assert!(server.select_output(&second));
        let right = std::array::from_fn(|_| {
            let window = client.window(&mut server, (100, 80));
            assert!(server.place_window(&window.id, (1200, 100).into()));
            window
        });
        assert!(server.set_keyboard_focus(Some(&right[2].id)));
        assert!(matches!(
            arrangement.apply(&mut server, layout),
            Progress::Applied
        ));
        settle(&mut client, &mut server, &right.iter().collect::<Vec<_>>());
        Self {
            server,
            client,
            arrangement,
            layout,
            first,
            second,
            left,
            right,
        }
    }

    fn operation(&mut self, source: &WindowId, operation: LayoutOperation) {
        self.arrangement
            .operation(&mut self.server, self.layout, &[0.5, 1.], source, operation)
            .unwrap();
    }

    fn slots(&self, windows: &[Native; 3]) -> [Rectangle<i32, Logical>; 3] {
        std::array::from_fn(|index| slot(&self.server, &windows[index]))
    }
}

#[test]
fn each_head_keeps_its_columns_widths_rows_and_viewport_when_the_other_head_is_operated() {
    let mut desktop = Desktop::new();
    let left = desktop.slots(&desktop.left);
    let source = desktop.right[2].id.clone();
    assert_eq!(left[2].size, (496, 600).into());
    assert_eq!(
        slot(&desktop.server, &desktop.right[2]).size,
        (396, 500).into()
    );
    desktop.server.select_output(&desktop.first);
    desktop.operation(&source, LayoutOperation::ToggleFullWidth);
    assert_eq!(slot(&desktop.server, &desktop.right[2]).size.w, 800);
    desktop.operation(&source, LayoutOperation::Move(commands::Direction::Left));
    assert_eq!(desktop.slots(&desktop.left), left);
    assert!(
        slot(&desktop.server, &desktop.right[2]).loc.x
            < slot(&desktop.server, &desktop.right[1]).loc.x
    );
    desktop.operation(&source, LayoutOperation::ToggleFullWidth);
    desktop.operation(
        &source,
        LayoutOperation::Join(afar_control::HorizontalDirection::Left),
    );
    settle(
        &mut desktop.client,
        &mut desktop.server,
        &desktop.right.iter().collect::<Vec<_>>(),
    );
    assert_eq!(
        desktop.arrangement.focus_target(
            &desktop.server,
            desktop.layout,
            &source,
            commands::Direction::Up
        ),
        Some(desktop.right[0].id.clone())
    );
    assert_eq!(
        desktop.arrangement.focus_target(
            &desktop.server,
            desktop.layout,
            &source,
            commands::Direction::Down
        ),
        None
    );
    assert_eq!(
        slot(&desktop.server, &desktop.right[2]).loc.x,
        slot(&desktop.server, &desktop.right[0]).loc.x
    );
    assert_eq!(slot(&desktop.server, &desktop.right[2]).size.h, 246);
    let right = desktop.slots(&desktop.right);
    assert!(desktop.server.set_keyboard_focus(Some(&desktop.left[0].id)));
    assert!(matches!(
        desktop
            .arrangement
            .apply(&mut desktop.server, desktop.layout),
        Progress::Applied
    ));
    assert_ne!(desktop.slots(&desktop.left), left);
    assert_eq!(desktop.slots(&desktop.right), right);
    assert!(desktop.server.set_keyboard_focus(Some(&source)));
    desktop
        .arrangement
        .apply(&mut desktop.server, desktop.layout);
    assert_eq!(desktop.slots(&desktop.right), right);
    desktop.client.sync(&mut desktop.server);
    for window in &desktop.left {
        assert!(
            desktop.server.window_pending(&window.id).is_none(),
            "another head's commands must not resize this client"
        );
    }
}

#[test]
fn a_mode_handshake_on_one_head_does_not_block_local_commands_but_defers_a_global_configure() {
    let mut desktop = Desktop::new();
    desktop.left[0].top.set_fullscreen(None);
    desktop.client.sync(&mut desktop.server);
    assert!(
        desktop
            .server
            .window(&desktop.left[0].id)
            .unwrap()
            .is_changing_mode()
    );
    let source = desktop.right[2].id.clone();
    desktop.operation(&source, LayoutOperation::ToggleFullWidth);
    assert_eq!(slot(&desktop.server, &desktop.right[2]).size.w, 800);
    let left = desktop.slots(&desktop.left);
    let right = desktop.slots(&desktop.right);
    desktop.client.sync(&mut desktop.server);
    let configures = desktop.client.probe.sizes.len();
    let candidate = crate::config::Layout {
        column_width: 0.75,
        ..desktop.layout
    };
    assert!(matches!(
        desktop
            .arrangement
            .configure(&mut desktop.server, candidate),
        Progress::Input
    ));
    desktop.client.sync(&mut desktop.server);
    assert_eq!(
        desktop.client.probe.sizes.len(),
        configures,
        "a rejected layout must not partially configure another head"
    );
    assert_eq!(desktop.slots(&desktop.left), left);
    assert_eq!(desktop.slots(&desktop.right), right);
    desktop
        .client
        .commit(&mut desktop.server, &desktop.left[0].surface, (1000, 600));
    assert!(matches!(
        desktop
            .arrangement
            .configure(&mut desktop.server, candidate),
        Progress::Applied
    ));
    assert_eq!(slot(&desktop.server, &desktop.left[1]).size.w, 744);
    assert_eq!(slot(&desktop.server, &desktop.right[1]).size.w, 594);
    assert_eq!(desktop.server.keyboard_focus(), Some(&source));
}

#[test]
fn pointer_resize_and_drop_use_the_sources_head_even_when_another_heads_mode_is_pending() {
    let mut desktop = Desktop::new();
    let _pointer = desktop
        .client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&desktop.client.queue.handle(), ());
    desktop.client.sync(&mut desktop.server);
    desktop.left[0].top.set_fullscreen(None);
    desktop.client.sync(&mut desktop.server);
    desktop.server.select_output(&desktop.first);
    let left = desktop.slots(&desktop.left);
    let source = desktop.right[2].id.clone();
    let initial = slot(&desktop.server, &desktop.right[2]);
    let start = initial.loc.to_f64() + Point::from((200., 200.));
    desktop.server.pointer_motion(start, InputTime::now());
    assert!(desktop.server.begin_pointer_window_interaction(
        &source,
        272,
        InputTime::now(),
        Some(ResizeEdge::BottomRight)
    ));
    desktop
        .server
        .pointer_motion(start + Point::from((32., -40.)), InputTime::now());
    assert!(
        desktop
            .arrangement
            .update_resize(&mut desktop.server, desktop.layout)
    );
    assert_eq!(
        slot(&desktop.server, &desktop.right[2]).size,
        (428, 460).into()
    );
    assert_eq!(desktop.slots(&desktop.left), left);
    settle(
        &mut desktop.client,
        &mut desktop.server,
        &desktop.right.iter().collect::<Vec<_>>(),
    );
    desktop
        .server
        .pointer_button(272, ButtonState::Released, InputTime::now());
    assert!(
        desktop
            .arrangement
            .update_resize(&mut desktop.server, desktop.layout)
    );
    settle(
        &mut desktop.client,
        &mut desktop.server,
        &desktop.right.iter().collect::<Vec<_>>(),
    );
    let position = desktop
        .server
        .window(&source)
        .unwrap()
        .location()
        .unwrap()
        .to_f64()
        + Point::from((100., 200.));
    desktop.server.pointer_motion(position, InputTime::now());
    assert!(
        desktop
            .server
            .begin_pointer_window_interaction(&source, 272, InputTime::now(), None)
    );
    let destination = slot(&desktop.server, &desktop.right[1]);
    desktop.server.pointer_motion(
        destination.loc.to_f64() + Point::from((100., 20.)),
        InputTime::now(),
    );
    desktop
        .arrangement
        .update_drop_preview(&mut desktop.server, desktop.layout, false);
    desktop.client.sync(&mut desktop.server);
    let configures = desktop.client.probe.sizes.len();
    desktop
        .arrangement
        .update_drop_preview(&mut desktop.server, desktop.layout, false);
    desktop.client.sync(&mut desktop.server);
    assert_eq!(desktop.client.probe.sizes.len(), configures);
    desktop
        .server
        .pointer_button(272, ButtonState::Released, InputTime::now());
    let movement = desktop.server.take_window_move_drop().unwrap();
    desktop
        .arrangement
        .drop_window(&mut desktop.server, desktop.layout, &movement)
        .unwrap();
    settle(
        &mut desktop.client,
        &mut desktop.server,
        &desktop.right.iter().collect::<Vec<_>>(),
    );
    assert_eq!(
        slot(&desktop.server, &desktop.right[2]).loc.x,
        slot(&desktop.server, &desktop.right[1]).loc.x
    );
    assert!(
        slot(&desktop.server, &desktop.right[2]).loc.y
            < slot(&desktop.server, &desktop.right[1]).loc.y
    );
    assert_eq!(desktop.slots(&desktop.left), left);
    assert!(
        desktop
            .server
            .window(&desktop.left[0].id)
            .unwrap()
            .is_changing_mode()
    );
}

#[test]
fn edge_panning_uses_local_bounds_and_unplugging_its_head_stops_the_seat_timer() {
    let mut desktop = Desktop::new();
    let _pointer = desktop
        .client
        .probe
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&desktop.client.queue.handle(), ());
    desktop.client.sync(&mut desktop.server);
    desktop.server.select_output(&desktop.first);
    let left = desktop.slots(&desktop.left);
    let right = desktop.slots(&desktop.right);
    let source = desktop.right[2].id.clone();
    desktop.server.pointer_motion(
        right[2].loc.to_f64() + Point::from((200., 200.)),
        InputTime::now(),
    );
    assert!(
        desktop
            .server
            .begin_pointer_window_interaction(&source, 272, InputTime::now(), None)
    );
    desktop
        .server
        .pointer_motion((1201., 300.).into(), InputTime::now());
    let dragged = desktop.server.window(&source).unwrap().location();
    let mut timer = crate::policy::edge_scroll::EdgeScroll::new().unwrap();
    desktop
        .arrangement
        .update_edge_scroll(&mut desktop.server, desktop.layout, &mut timer)
        .unwrap();
    assert_eq!(
        poll(
            &mut [PollFd::new(&timer.fd(), PollFlags::IN)],
            Some(&Timespec::try_from(Duration::from_secs(2)).unwrap())
        )
        .unwrap(),
        1
    );
    assert!(
        desktop
            .arrangement
            .update_edge_scroll(&mut desktop.server, desktop.layout, &mut timer)
            .unwrap()
    );
    assert!(slot(&desktop.server, &desktop.right[1]).loc.x > right[1].loc.x);
    assert_eq!(desktop.server.window(&source).unwrap().location(), dragged);
    assert_eq!(desktop.slots(&desktop.left), left);
    assert!(desktop.server.remove_output(&desktop.second));
    desktop
        .arrangement
        .update_edge_scroll(&mut desktop.server, desktop.layout, &mut timer)
        .unwrap();
    assert_eq!(
        poll(
            &mut [PollFd::new(&timer.fd(), PollFlags::IN)],
            Some(&Timespec::try_from(Duration::from_millis(100)).unwrap())
        )
        .unwrap(),
        0
    );
    assert_eq!(desktop.slots(&desktop.left), left);
    assert!(!desktop.server.window_interacting());
}

#[test]
fn continuous_output_replacement_preserves_layout_but_removal_retires_its_policy_lifetime() {
    let mut desktop = Desktop::new();
    let source = desktop.left[2].id.clone();
    desktop.operation(&source, LayoutOperation::ToggleFullWidth);
    desktop.operation(&source, LayoutOperation::Move(commands::Direction::Left));
    desktop.operation(&source, LayoutOperation::CenterColumn);
    let left = desktop.slots(&desktop.left);
    let right = desktop.slots(&desktop.right);
    let configuration = desktop
        .server
        .outputs()
        .find(|(output, _)| *output == &desktop.first)
        .unwrap()
        .1;
    let lifetime = desktop.server.output_layout_id(&desktop.first).unwrap();
    assert!(desktop.server.replace_output(
        &desktop.first,
        OutputDescription::nested(),
        configuration
    ));
    assert!(!desktop.server.select_output(&desktop.first));
    desktop
        .arrangement
        .apply(&mut desktop.server, desktop.layout);
    assert_eq!(desktop.slots(&desktop.left), left);
    assert_eq!(desktop.slots(&desktop.right), right);
    let replacement = desktop
        .server
        .window(&source)
        .unwrap()
        .output_identity()
        .unwrap();
    assert_eq!(
        desktop.server.output_layout_id(&replacement),
        Some(lifetime.clone())
    );
    assert!(desktop.server.remove_output(&replacement));
    // No layout update occurs before the same connector name is published again.
    assert!(
        desktop
            .server
            .publish_output(OutputDescription::nested(), configuration)
    );
    let fresh = desktop
        .server
        .outputs()
        .find(|(output, _)| output.name() == "afar-nested-0")
        .unwrap()
        .0
        .downgrade();
    assert_ne!(desktop.server.output_layout_id(&fresh), Some(lifetime));
    assert!(desktop.server.select_output(&fresh));
    let new = desktop.client.window(&mut desktop.server, (100, 80));
    assert!(desktop.server.place_window(&new.id, (0, 0).into()));
    assert!(desktop.server.set_keyboard_focus(Some(&new.id)));
    desktop
        .arrangement
        .apply(&mut desktop.server, desktop.layout);
    assert_eq!(
        slot(&desktop.server, &new),
        Rectangle::new((0, 0).into(), (496, 600).into())
    );
    assert_eq!(desktop.slots(&desktop.right), right);
    assert_eq!(
        desktop
            .server
            .window(&desktop.right[0].id)
            .unwrap()
            .output_identity(),
        Some(desktop.second)
    );
}
