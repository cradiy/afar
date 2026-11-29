use super::*;
use crate::policy::{
    layout::{LayoutOperation, Progress},
    tests::output_layout::{Desktop, settle},
};

fn desktop() -> Desktop {
    Desktop::new(master(0.6, 10).layout)
}

fn settle_right(desktop: &mut Desktop) {
    settle(
        &mut desktop.client,
        &mut desktop.server,
        &desktop.right.iter().collect::<Vec<_>>(),
    );
}

#[test]
fn each_head_keeps_its_master_ratio_weights_and_order_through_reordering_and_window_exit() {
    let mut desktop = desktop();
    let left = desktop.slots(&desktop.left);
    assert_eq!(left[0].size, (594, 600).into());
    assert_eq!(
        slot(&desktop.server, &desktop.right[0]),
        Rectangle::new((1200, 100).into(), (474, 500).into())
    );
    desktop.server.select_output(&desktop.first);
    desktop
        .arrangement
        .resize_by(
            &mut desktop.server,
            desktop.layout,
            &desktop.right[0].id,
            (80, 0).into(),
        )
        .unwrap();
    settle_right(&mut desktop);
    desktop
        .arrangement
        .resize_by(
            &mut desktop.server,
            desktop.layout,
            &desktop.right[1].id,
            (0, 40).into(),
        )
        .unwrap();
    settle_right(&mut desktop);
    assert_eq!(slot(&desktop.server, &desktop.right[0]).size.w, 554);
    assert_eq!(
        slot(&desktop.server, &desktop.right[1]).size,
        (236, 285).into()
    );
    assert_eq!(
        slot(&desktop.server, &desktop.right[2]).size,
        (236, 205).into()
    );
    assert_eq!(desktop.slots(&desktop.left), left);
    assert!(desktop.arrangement.swap(
        &mut desktop.server,
        desktop.layout,
        &desktop.right[0].id,
        &desktop.right[1].id
    ));
    settle_right(&mut desktop);
    assert_eq!(
        slot(&desktop.server, &desktop.right[1]).size,
        (554, 500).into()
    );
    assert_eq!(desktop.slots(&desktop.left), left);
    assert!(!desktop.arrangement.swap(
        &mut desktop.server,
        desktop.layout,
        &desktop.left[0].id,
        &desktop.right[1].id
    ));
    assert_eq!(
        desktop
            .arrangement
            .operation(
                &mut desktop.server,
                desktop.layout,
                &[],
                &desktop.left[2].id,
                LayoutOperation::Move(commands::Direction::Right)
            )
            .unwrap(),
        OperationOutcome::Unchanged
    );
    assert!(
        desktop
            .server
            .set_keyboard_focus(Some(&desktop.right[1].id))
    );
    desktop.right[2].top.destroy();
    desktop.right[2]._xdg.destroy();
    desktop.right[2].surface.destroy();
    desktop.client.sync(&mut desktop.server);
    desktop
        .arrangement
        .apply(&mut desktop.server, desktop.layout);
    assert_eq!(
        slot(&desktop.server, &desktop.right[0]).size,
        (236, 500).into()
    );
    assert_eq!(desktop.slots(&desktop.left), left);
    for window in &desktop.left {
        assert!(
            desktop.server.window_pending(&window.id).is_none(),
            "another head's commands or exits must not configure this client"
        );
    }
    assert_eq!(desktop.server.keyboard_focus(), Some(&desktop.right[1].id));
}

#[test]
fn a_pending_mode_only_blocks_its_own_operations_and_global_reconfiguration_is_atomic() {
    let mut desktop = desktop();
    desktop.left[0].top.set_fullscreen(None);
    desktop.client.sync(&mut desktop.server);
    let left = desktop.slots(&desktop.left);
    let source = desktop.right[0].id.clone();
    desktop.server.select_output(&desktop.first);
    desktop
        .arrangement
        .resize_by(&mut desktop.server, desktop.layout, &source, (80, 0).into())
        .unwrap();
    settle_right(&mut desktop);
    desktop.operation(&source, LayoutOperation::Move(commands::Direction::Right));
    settle_right(&mut desktop);
    assert_eq!(desktop.slots(&desktop.left), left);
    assert!(
        desktop
            .server
            .window(&desktop.left[0].id)
            .unwrap()
            .is_changing_mode()
    );
    assert_eq!(slot(&desktop.server, &desktop.right[0]).size.w, 236);
    assert!(
        desktop.right[1..]
            .iter()
            .any(|window| slot(&desktop.server, window).size.w == 554)
    );
    let right = desktop.slots(&desktop.right);
    let candidate = master(0.5, 12).layout;
    desktop.client.sync(&mut desktop.server);
    let configures = desktop.client.probe.sizes.len();
    assert!(matches!(
        desktop
            .arrangement
            .configure(&mut desktop.server, candidate),
        Progress::Commit
    ));
    desktop.client.sync(&mut desktop.server);
    assert_eq!(
        desktop.client.probe.sizes.len(),
        configures,
        "reconfiguration must not partially update the healthy head"
    );
    assert_eq!(desktop.slots(&desktop.left), left);
    assert_eq!(desktop.slots(&desktop.right), right);
    desktop
        .arrangement
        .set_floating(
            &mut desktop.server,
            desktop.layout,
            &desktop.right[2].id,
            Some(Rectangle::new((1300, 200).into(), (300, 200).into())),
        )
        .unwrap();
    desktop
        .client
        .commit(&mut desktop.server, &desktop.right[2].surface, (300, 200));
    assert!(
        desktop
            .server
            .window(&desktop.right[2].id)
            .unwrap()
            .has_floating_override()
    );
    assert_eq!(desktop.slots(&desktop.left), left);
    desktop
        .client
        .commit(&mut desktop.server, &desktop.left[0].surface, (1000, 600));
    assert!(matches!(
        desktop
            .arrangement
            .configure(&mut desktop.server, candidate),
        Progress::Applied
    ));
    assert_eq!(slot(&desktop.server, &desktop.left[0]).size.w, 494);
    assert_eq!(slot(&desktop.server, &desktop.right[1]).size.w, 394);
    assert_eq!(desktop.server.keyboard_focus(), Some(&desktop.right[2].id));
}

#[test]
fn pointer_resize_and_cancellation_restore_only_the_source_heads_adjustments() {
    let mut desktop = desktop();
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
    let right = desktop.slots(&desktop.right);
    let source = desktop.right[0].id.clone();
    let start = right[0].loc.to_f64() + Point::from((450., 200.));
    desktop.server.pointer_motion(start, InputTime::now());
    assert!(desktop.server.begin_pointer_window_interaction(
        &source,
        272,
        InputTime::now(),
        Some(ResizeEdge::Right)
    ));
    desktop
        .server
        .pointer_motion(start + Point::from((50., 0.)), InputTime::now());
    assert!(
        desktop
            .arrangement
            .update_resize(&mut desktop.server, desktop.layout)
    );
    settle_right(&mut desktop);
    assert_eq!(slot(&desktop.server, &desktop.right[0]).size.w, 524);
    assert_eq!(desktop.slots(&desktop.left), left);
    desktop.server.set_input_active(false);
    assert!(
        desktop
            .arrangement
            .update_resize(&mut desktop.server, desktop.layout)
    );
    desktop.server.set_input_active(true);
    desktop
        .arrangement
        .apply(&mut desktop.server, desktop.layout);
    settle_right(&mut desktop);
    assert_eq!(desktop.slots(&desktop.right), right);
    assert_eq!(desktop.slots(&desktop.left), left);
    assert!(!desktop.server.window_interacting());
}

#[test]
fn output_replacement_keeps_local_adjustments_and_a_removed_lifetime_cannot_seed_a_new_head() {
    let mut desktop = desktop();
    desktop
        .arrangement
        .resize_by(
            &mut desktop.server,
            desktop.layout,
            &desktop.right[0].id,
            (80, 0).into(),
        )
        .unwrap();
    settle_right(&mut desktop);
    desktop
        .arrangement
        .resize_by(
            &mut desktop.server,
            desktop.layout,
            &desktop.right[1].id,
            (0, 40).into(),
        )
        .unwrap();
    settle_right(&mut desktop);
    assert!(desktop.arrangement.swap(
        &mut desktop.server,
        desktop.layout,
        &desktop.right[0].id,
        &desktop.right[1].id
    ));
    settle_right(&mut desktop);
    let left = desktop.slots(&desktop.left);
    let right = desktop.slots(&desktop.right);
    let configuration = desktop
        .server
        .outputs()
        .find(|(output, _)| *output == &desktop.second)
        .unwrap()
        .1;
    let description = || OutputDescription {
        name: "DP-1".into(),
        ..OutputDescription::nested()
    };
    assert!(
        desktop
            .server
            .replace_output(&desktop.second, description(), configuration)
    );
    desktop
        .arrangement
        .apply(&mut desktop.server, desktop.layout);
    assert_eq!(desktop.slots(&desktop.left), left);
    assert_eq!(desktop.slots(&desktop.right), right);
    let replacement = desktop
        .server
        .window(&desktop.right[0].id)
        .unwrap()
        .output_identity()
        .unwrap();
    assert!(desktop.server.remove_output(&replacement));
    assert!(desktop.server.publish_output(description(), configuration));
    let fresh = desktop
        .server
        .outputs()
        .find(|(output, _)| output.name() == "DP-1")
        .unwrap()
        .0
        .downgrade();
    assert!(desktop.server.select_output(&fresh));
    let new = std::array::from_fn::<_, 2, _>(|_| {
        let window = desktop.client.window(&mut desktop.server, (100, 80));
        assert!(
            desktop
                .server
                .place_window(&window.id, configuration.location)
        );
        window
    });
    desktop
        .arrangement
        .apply(&mut desktop.server, desktop.layout);
    assert_eq!(
        slot(&desktop.server, &new[0]),
        Rectangle::new((1200, 100).into(), (474, 500).into())
    );
    assert_eq!(
        slot(&desktop.server, &new[1]),
        Rectangle::new((1684, 100).into(), (316, 500).into())
    );
    assert_eq!(desktop.slots(&desktop.left), left);
}

#[test]
fn master_stack_move_triggers_elevated_swap_animation_before_settling() {
    use std::time::{Duration, Instant};

    let mut desktop = desktop();
    settle_right(&mut desktop);
    desktop.server.enable_motion();
    let source = desktop.right[1].id.clone();
    let target = desktop.right[2].id.clone();
    let stack_slot = slot(&desktop.server, &desktop.right[1]);
    let stack_center_x = f64::from(stack_slot.loc.x) + f64::from(stack_slot.size.w) * 0.5;
    desktop.operation(&source, LayoutOperation::Move(commands::Direction::Down));

    let start = Instant::now();
    assert!(
        desktop
            .server
            .advance_motion(start + Duration::from_millis(55))
    );
    let moved_size = desktop.server.window(&source).unwrap().displayed_size().unwrap();
    let displaced_size = desktop.server.window(&target).unwrap().displayed_size().unwrap();
    let moved_loc = desktop
        .server
        .window(&source)
        .unwrap()
        .displayed_location()
        .unwrap();
    let displaced_loc = desktop
        .server
        .window(&target)
        .unwrap()
        .displayed_location()
        .unwrap();
    assert!(moved_size.w > f64::from(stack_slot.size.w));
    assert!(displaced_size.w < f64::from(stack_slot.size.w));
    assert!(moved_loc.x + moved_size.w * 0.5 > stack_center_x + 5.0);
    assert!(displaced_loc.x + displaced_size.w * 0.5 < stack_center_x - 5.0);
    assert!(
        !desktop
            .server
            .advance_motion(start + Duration::from_secs(2))
    );
}
