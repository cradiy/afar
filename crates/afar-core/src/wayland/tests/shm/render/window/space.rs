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
