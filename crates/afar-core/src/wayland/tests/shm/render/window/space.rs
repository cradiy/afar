use super::scene::{Canvas, solid};
use super::*;
use crate::wayland::SpaceKind;
use wayland_protocols::xdg::shell::server::xdg_toplevel;

fn xdg_suspended(events: &Events) -> Option<bool> {
    events.states.last().map(|bytes| {
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&chunk| u32::from_ne_bytes(chunk))
            .any(|state| state == xdg_toplevel::State::Suspended as u32)
    })
}

#[test]
fn switching_spaces_hides_suspends_and_restores_focus_while_agent_space_stays_active_and_isolated() {
    let mut canvas = Canvas::new((120, 80), (0, 0), 1.);
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            size: (120, 80).into(),
            location: (0, 0).into(),
            scale: 1.,
            transform: Transform::Normal,
            refresh_millihertz: 60_000,
        },
    );
    let output = server.output_identity().unwrap();
    let space1 = server.active_space();
    let space2 = server.ensure_interactive_space(2).unwrap();
    let agent = server.create_agent_space("agent-worker");

    assert_eq!(server.space(space1).unwrap().kind, SpaceKind::Interactive);
    assert_eq!(server.space(space2).unwrap().kind, SpaceKind::Interactive);
    assert_eq!(server.space(agent).unwrap().kind, SpaceKind::Agent);
    assert_eq!(server.space(agent).unwrap().slot, None);

    let mut client = TestClient::connect(&mut server);
    let w1 = Native::new(&client);
    let red_buf = solid(&client, (40, 40), 0xffff0000);
    w1.map(&mut client, &mut server, &red_buf);
    let w1_id = w1.id(&server, &client);
    server.place_window(&w1_id, (10, 10).into());
    assert!(server.set_keyboard_focus(Some(&w1_id)));

    // Child dialog inherits parent's space and moves together as a branch.
    let child = Native::new(&client);
    child.top.set_parent(Some(&w1.top));
    let yellow_buf = solid(&client, (16, 16), 0xffffff00);
    child.map(&mut client, &mut server, &yellow_buf);
    let child_id = child.id(&server, &client);
    server.place_window(&child_id, (60, 20).into());
    assert_eq!(server.window(&child_id).unwrap().space(), space1);
    assert_eq!(xdg_suspended(&w1.events.lock().unwrap()), Some(false));

    let (space1_pixels, _, _) = canvas.render_on(&server, Some(&output));
    assert!(space1_pixels.contains(&0xffff0000));
    assert!(space1_pixels.contains(&0xffffff00));
    assert_eq!(server.window_under((20., 20.).into()).unwrap().window, w1_id);

    // Switch to space 2: space 1 windows disappear from rendering/hit-test and become suspended.
    assert!(server.switch_space(space2));
    client.sync(&mut server);
    assert_eq!(server.active_space(), space2);
    assert_eq!(server.keyboard_focus(), None);
    assert_eq!(xdg_suspended(&w1.events.lock().unwrap()), Some(true));
    let (space2_empty, _, _) = canvas.render_on(&server, Some(&output));
    assert!(!space2_empty.contains(&0xffff0000));
    assert!(!space2_empty.contains(&0xffffff00));
    assert!(server.window_under((20., 20.).into()).is_none());

    // Map an agent window in space 2 first then move it to the Agent space.
    let agent_win = Native::new(&client);
    let blue_buf = solid(&client, (30, 30), 0xff0000ff);
    agent_win.map(&mut client, &mut server, &blue_buf);
    let agent_id = agent_win.id(&server, &client);
    server.place_window(&agent_id, (15, 15).into());
    assert!(server.set_keyboard_focus(Some(&agent_id)));
    assert!(server.move_window_to_space(&agent_id, agent));
    client.sync(&mut server);

    // Agent window stays un-suspended in the background and cannot steal human focus.
    assert_eq!(server.keyboard_focus(), None);
    assert_eq!(
        xdg_suspended(&agent_win.events.lock().unwrap()),
        Some(false)
    );
    assert!(
        server
            .execute_window_operation(&agent_id, WindowOperation::Focus)
            .is_err()
    );

    // Switch back to space 1: w1 + child return un-suspended and focus is restored.
    assert!(server.switch_space(space1));
    assert_eq!(server.active_space(), space1);
    assert!(server.keyboard_focus().is_some());
    assert_eq!(canvas.render_on(&server, Some(&output)).0, space1_pixels);

    // Empty removal refuses active or non-empty spaces, removes truly empty ones.
    assert!(!server.remove_empty_space(space1));
    assert!(!server.remove_empty_space(agent));
    assert!(server.remove_empty_space(space2));
    assert!(server.space(space2).is_none());
}

#[test]
fn switching_spaces_with_motion_slides_outgoing_and_incoming_and_reverses_cleanly() {
    let mut canvas = Canvas::new((240, 120), (0, 0), 1.);
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            size: (240, 120).into(),
            location: (0, 0).into(),
            scale: 1.,
            transform: Transform::Normal,
            refresh_millihertz: 60_000,
        },
    );
    server.enable_motion();
    let output = server.output_identity().unwrap();
    let space1 = server.active_space();
    let space2 = server.ensure_interactive_space(2).unwrap();

    let mut client = TestClient::connect(&mut server);
    let w1 = Native::new(&client);
    let red = solid(&client, (40, 40), 0xffff0000);
    w1.map(&mut client, &mut server, &red);
    let w1_id = w1.id(&server, &client);
    server.place_window(&w1_id, (20, 20).into());

    assert!(server.switch_space(space2));
    let w2 = Native::new(&client);
    let blue = solid(&client, (40, 40), 0xff0000ff);
    w2.map(&mut client, &mut server, &blue);
    let w2_id = w2.id(&server, &client);
    server.place_window(&w2_id, (20, 20).into());

    let settle = Instant::now();
    server.advance_motion(settle);
    assert!(!server.advance_motion(settle + Duration::from_secs(2)));
    let (space2_pixels, _, _) = canvas.render_on(&server, Some(&output));
    assert!(space2_pixels.contains(&0xff0000ff));

    // Populate Space 1 cached visual and settle before timed switch test.
    assert!(server.switch_space(space1));
    let settle2 = Instant::now();
    server.advance_motion(settle2);
    assert!(!server.advance_motion(settle2 + Duration::from_secs(2)));
    let (space1_pixels, _, _) = canvas.render_on(&server, Some(&output));
    assert!(space1_pixels.contains(&0xffff0000));

    // Switch 1 -> 2: outgoing red slides left while incoming blue slides in from right.
    assert!(server.switch_space(space2));
    assert_eq!(server.state.closing.len(), 1);
    let start = Instant::now();
    assert!(server.advance_motion(start));
    assert!(server.advance_motion(start + Duration::from_millis(25)));

    let w2_origin = server.window(&w2_id).unwrap().displayed_location().unwrap();
    assert!(
        w2_origin.x > 20.0,
        "incoming space 2 window must slide in from the right, got x={}",
        w2_origin.x
    );
    let (mid_pixels, changed, _) = canvas.render_on(&server, Some(&output));
    assert!(changed);
    let has_red_tint = mid_pixels.iter().any(|&p| ((p >> 16) & 0xff) > 0);
    let has_blue_tint = mid_pixels.iter().any(|&p| (p & 0xff) > 0);
    assert!(has_red_tint && has_blue_tint, "mid-transition must render both spaces");
    assert!(
        server.window_under((25., 35.).into()).is_none(),
        "outgoing space snapshot must never capture input"
    );
    assert_eq!(
        server
            .window_under((w2_origin.x + 10., w2_origin.y + 10.).into())
            .map(|hit| hit.window),
        Some(w2_id.clone())
    );

    // Mid-flight reverse 2 -> 1 purges stale space 1 ghost and smoothly slides back.
    assert!(server.switch_space(space1));
    assert_eq!(server.state.closing.len(), 1);
    assert_eq!(server.state.closing[0].space_slide_source(), Some(space2));
    let w1_origin = server.window(&w1_id).unwrap().displayed_location().unwrap();
    assert!(
        w1_origin.x < 20.0,
        "returning to space 1 must slide in from the left, got x={}",
        w1_origin.x
    );

    let rev = Instant::now();
    assert!(server.advance_motion(rev));
    assert!(!server.advance_motion(rev + Duration::from_secs(2)));
    assert!(server.state.closing.is_empty());
    assert_eq!(server.window(&w1_id).unwrap().displayed_location(), Some((20., 20.).into()));
    assert_eq!(canvas.render_on(&server, Some(&output)).0, space1_pixels);
    assert!(!canvas.render_on(&server, Some(&output)).1);
}

#[test]
fn moving_window_between_interactive_spaces_with_motion_slides_out_and_in() {
    let mut canvas = Canvas::new((240, 120), (0, 0), 1.);
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            size: (240, 120).into(),
            location: (0, 0).into(),
            scale: 1.,
            transform: Transform::Normal,
            refresh_millihertz: 60_000,
        },
    );
    server.enable_motion();
    let output = server.output_identity().unwrap();
    let space1 = server.active_space();
    let space2 = server.ensure_interactive_space(2).unwrap();

    let mut client = TestClient::connect(&mut server);
    let w1 = Native::new(&client);
    let red = solid(&client, (40, 40), 0xffff0000);
    w1.map(&mut client, &mut server, &red);
    let w1_id = w1.id(&server, &client);
    server.place_window(&w1_id, (20, 20).into());

    let settle = Instant::now();
    server.advance_motion(settle);
    assert!(!server.advance_motion(settle + Duration::from_secs(2)));
    let (space1_pixels, _, _) = canvas.render_on(&server, Some(&output));
    assert!(space1_pixels.contains(&0xffff0000));

    // Sending w1 from active space 1 -> space 2 slides its snapshot right toward space 2.
    assert!(server.move_window_to_space(&w1_id, space2));
    assert_eq!(server.state.closing.len(), 1);
    assert_eq!(server.state.closing[0].space_slide_source(), Some(space1));
    let out_start = Instant::now();
    assert!(server.advance_motion(out_start));
    assert!(server.advance_motion(out_start + Duration::from_millis(25)));
    let (mid_out, changed, _) = canvas.render_on(&server, Some(&output));
    assert!(changed);
    let max_red_x = mid_out
        .iter()
        .enumerate()
        .filter(|(_, px)| (**px >> 16) & 0xff > 0)
        .map(|(idx, _)| idx % 240)
        .max()
        .expect("outgoing closing visual must remain visible mid-slide");
    assert!(
        max_red_x >= 60,
        "moving right to space 2 must shift closing visual past x=60, got max_red_x={max_red_x}"
    );
    assert!(!server.advance_motion(out_start + Duration::from_secs(2)));
    assert!(server.state.closing.is_empty());
    let (empty_pixels, _, _) = canvas.render_on(&server, Some(&output));
    assert!(!empty_pixels.iter().any(|px| ((*px >> 16) & 0xff) > 0));

    // Moving w1 back from space 2 -> active space 1 slides it in from the right.
    assert!(server.move_window_to_space(&w1_id, space1));
    let in_origin = server.window(&w1_id).unwrap().displayed_location().unwrap();
    assert!(
        in_origin.x > 20.0,
        "returning from space 2 must enter from the right, got x={}",
        in_origin.x
    );
    let in_start = Instant::now();
    assert!(server.advance_motion(in_start));
    assert!(!server.advance_motion(in_start + Duration::from_secs(2)));
    assert_eq!(
        server.window(&w1_id).unwrap().displayed_location(),
        Some((20., 20.).into())
    );
    assert_eq!(canvas.render_on(&server, Some(&output)).0, space1_pixels);
}

#[test]
fn sticky_windows_follow_interactive_spaces_without_sliding_and_clear_on_explicit_move() {
    use std::time::{Duration, Instant};

    let mut canvas = Canvas::new((200, 120), (0, 0), 1.);
    let mut server = WaylandServer::new().unwrap();
    server.enable_motion();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            size: (200, 120).into(),
            location: (0, 0).into(),
            scale: 1.,
            transform: Transform::Normal,
            refresh_millihertz: 60_000,
        },
    );
    let output = server.output_identity().unwrap();
    let space1 = server.active_space();
    let space2 = server.ensure_interactive_space(2).unwrap();
    let agent = server.create_agent_space("agent-worker");

    let mut client = TestClient::connect(&mut server);
    let w1 = Native::new(&client);
    let pip = Native::new(&client);
    let w2 = Native::new(&client);
    let red = solid(&client, (50, 40), 0xffff0000);
    let green = solid(&client, (30, 20), 0xff00ff00);
    let blue = solid(&client, (50, 40), 0xff0000ff);
    w1.map(&mut client, &mut server, &red);
    pip.map(&mut client, &mut server, &green);
    w2.map(&mut client, &mut server, &blue);
    let w1_id = w1.id(&server, &client);
    let pip_id = pip.id(&server, &client);
    let w2_id = w2.id(&server, &client);
    assert!(server.place_window(&w1_id, (10, 10).into()));
    assert!(server.place_window(&pip_id, (150, 80).into()));
    assert!(server.place_window(&w2_id, (10, 10).into()));
    assert!(server.move_window_to_space(&w2_id, space2));

    assert!(server.set_keyboard_focus(Some(&w1_id)));
    assert_eq!(
        server.set_window_sticky(&pip_id, Some(true)),
        Ok(OperationOutcome::Applied)
    );
    assert!(server.window_sticky(&pip_id));
    let settle = Instant::now();
    server.advance_motion(settle);
    assert!(!server.advance_motion(settle + Duration::from_secs(2)));
    let _ = canvas.render_on(&server, Some(&output));

    // Switch to space 2: pip follows without sliding, stays un-suspended, and w2 gets focus.
    assert!(server.switch_space(space2));
    client.sync(&mut server);
    assert_eq!(server.window(&pip_id).unwrap().space(), space2);
    assert_eq!(
        server.window(&pip_id).unwrap().displayed_location(),
        Some((150., 80.).into()),
        "sticky window must stay anchored without sliding during space switch"
    );
    assert_eq!(xdg_suspended(&pip.events.lock().unwrap()), Some(false));
    assert_eq!(xdg_suspended(&w1.events.lock().unwrap()), Some(true));
    assert_eq!(server.keyboard_focus(), Some(&w2_id));
    let (space2_px, _, _) = canvas.render_on(&server, Some(&output));
    assert_eq!(space2_px[90 * 200 + 160], 0xff00ff00);
    assert_eq!(server.window_under((160., 90.).into()).unwrap().window, pip_id);

    // Explicit move to space 1 clears sticky so switching back to space 2 leaves pip behind.
    assert!(server.move_window_to_space(&pip_id, space1));
    assert!(!server.window_sticky(&pip_id));
    assert_eq!(server.window(&pip_id).unwrap().space(), space1);

    // Agent Space windows cannot become sticky.
    let agent_win = Native::new(&client);
    let yellow = solid(&client, (20, 20), 0xffffff00);
    agent_win.map(&mut client, &mut server, &yellow);
    let agent_id = agent_win.id(&server, &client);
    assert!(server.place_window(&agent_id, (5, 5).into()));
    assert!(server.move_window_to_space(&agent_id, agent));
    assert_eq!(
        server.set_window_sticky(&agent_id, Some(true)),
        Err(OperationError::Unsupported)
    );
}

#[test]
fn named_scratchpads_toggle_overlay_suspend_focus_stack_above_and_cleanup_cleanly() {
    let mut canvas = Canvas::new((160, 120), (0, 0), 1.);
    let mut server = WaylandServer::new().unwrap();
    server.publish_output(
        OutputDescription::nested(),
        OutputConfiguration {
            size: (160, 120).into(),
            location: (0, 0).into(),
            scale: 1.,
            transform: Transform::Normal,
            refresh_millihertz: 60_000,
        },
    );
    let output = server.output_identity().unwrap();
    let space1 = server.active_space();
    let space2 = server.ensure_interactive_space(2).unwrap();

    let mut client = TestClient::connect(&mut server);
    let main_win = Native::new(&client);
    let pad_default = Native::new(&client);
    let pad_notes = Native::new(&client);
    let space2_win = Native::new(&client);
    let red = solid(&client, (100, 80), 0xffff0000);
    let green = solid(&client, (60, 40), 0xff00ff00);
    let cyan = solid(&client, (60, 40), 0xff00ffff);
    let blue = solid(&client, (100, 80), 0xff0000ff);
    main_win.map(&mut client, &mut server, &red);
    pad_default.map(&mut client, &mut server, &green);
    pad_notes.map(&mut client, &mut server, &cyan);
    space2_win.map(&mut client, &mut server, &blue);

    let main_id = main_win.id(&server, &client);
    let pad_default_id = pad_default.id(&server, &client);
    let pad_notes_id = pad_notes.id(&server, &client);
    let space2_id = space2_win.id(&server, &client);
    assert!(server.place_window(&main_id, (20, 20).into()));
    assert!(server.place_window(&pad_default_id, (40, 30).into()));
    assert!(server.place_window(&pad_notes_id, (40, 30).into()));
    assert!(server.place_window(&space2_id, (20, 20).into()));
    assert!(server.move_window_to_space(&space2_id, space2));

    // Empty scratchpad toggle is a clean no-op.
    assert!(!server.toggle_scratchpad("default"));
    assert_eq!(server.active_scratchpad(), None);

    // Send pad_default and pad_notes to named scratchpads: both hide, suspend, and restore main focus.
    assert!(server.set_keyboard_focus(Some(&pad_default_id)));
    assert_eq!(
        server.toggle_window_scratchpad(&pad_default_id, "default"),
        Ok(OperationOutcome::Applied)
    );
    assert_eq!(
        server.toggle_window_scratchpad(&pad_notes_id, "notes"),
        Ok(OperationOutcome::Applied)
    );
    client.sync(&mut server);
    assert!(server.window_scratchpad_hidden(&pad_default_id));
    assert!(server.window_scratchpad_hidden(&pad_notes_id));
    assert_eq!(server.keyboard_focus(), Some(&main_id));
    assert_eq!(xdg_suspended(&pad_default.events.lock().unwrap()), Some(true));
    assert_eq!(xdg_suspended(&pad_notes.events.lock().unwrap()), Some(true));
    let (hidden_px, _, _) = canvas.render_on(&server, Some(&output));
    assert_eq!(hidden_px[50 * 160 + 60], 0xffff0000);
    assert_eq!(server.window_under((60., 50.).into()).unwrap().window, main_id);

    // Summon "default": renders ON TOP OF main_win, un-suspends, receives focus, and follows to space 2.
    assert!(server.toggle_scratchpad("default"));
    client.sync(&mut server);
    assert_eq!(server.active_scratchpad(), Some("default"));
    assert!(!server.window_scratchpad_hidden(&pad_default_id));
    assert_eq!(server.keyboard_focus(), Some(&pad_default_id));
    assert_eq!(xdg_suspended(&pad_default.events.lock().unwrap()), Some(false));
    let (shown_px, _, _) = canvas.render_on(&server, Some(&output));
    assert_eq!(shown_px[50 * 160 + 60], 0xff00ff00);
    assert_eq!(shown_px[25 * 160 + 25], 0xffff0000);
    assert_eq!(
        server.window_under((60., 50.).into()).unwrap().window,
        pad_default_id
    );

    assert!(server.switch_space(space2));
    client.sync(&mut server);
    let (space2_with_pad, _, _) = canvas.render_on(&server, Some(&output));
    assert_eq!(space2_with_pad[50 * 160 + 60], 0xff00ff00);
    assert_eq!(space2_with_pad[25 * 160 + 25], 0xff0000ff);

    // Switching to "notes" hides "default" and reveals "notes" on top of space 2.
    assert!(server.toggle_scratchpad("notes"));
    client.sync(&mut server);
    assert_eq!(server.active_scratchpad(), Some("notes"));
    assert!(server.window_scratchpad_hidden(&pad_default_id));
    assert_eq!(xdg_suspended(&pad_default.events.lock().unwrap()), Some(true));
    assert_eq!(xdg_suspended(&pad_notes.events.lock().unwrap()), Some(false));
    assert_eq!(server.keyboard_focus(), Some(&pad_notes_id));
    let (notes_px, _, _) = canvas.render_on(&server, Some(&output));
    assert_eq!(notes_px[50 * 160 + 60], 0xff00ffff);

    // Toggling "notes" again hides it and restores focus to space 2's window.
    assert!(server.toggle_scratchpad("notes"));
    client.sync(&mut server);
    assert_eq!(server.active_scratchpad(), None);
    assert_eq!(server.keyboard_focus(), Some(&space2_id));
    let (space2_clean, _, _) = canvas.render_on(&server, Some(&output));
    assert_eq!(space2_clean[50 * 160 + 60], 0xff0000ff);

    // Explicitly activating a hidden scratchpad window reveals its scratchpad automatically.
    assert!(server.activate_window(&pad_default_id));
    assert_eq!(server.active_scratchpad(), Some("default"));
    assert_eq!(server.keyboard_focus(), Some(&pad_default_id));

    // Promoting the sole window out of "default" clears active_scratchpad and returns it to normal space.
    assert_eq!(
        server.toggle_window_scratchpad(&pad_default_id, "default"),
        Ok(OperationOutcome::Applied)
    );
    assert_eq!(server.window_scratchpad(&pad_default_id), None);
    assert_eq!(server.active_scratchpad(), None);
    assert!(server.switch_space(space1));
    assert_eq!(server.window(&pad_default_id).unwrap().space(), space2);
}
