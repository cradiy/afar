use super::*;

#[test]
fn a_reconnected_input_method_can_compose_in_the_existing_focused_text_input() {
    let mut server = server();
    let mut ime = Ime::new(&mut server);
    let mut client = TestClient::connect(&mut server);
    let (_native, _image, id, text, text_log) = app(&mut client, &mut server, (1, 2));
    let (_keyboard, keys) = keyboard::bind(&mut client, &mut server);
    server.set_keyboard_focus(Some(&id));
    enable(&text);
    text.set_surrounding_text("existing text".into(), 13, 13);
    text.commit();
    client.sync(&mut server);
    ime.sync(&mut server);
    let _grab = ime.grab(&mut server);
    ime.keymap(&mut server);
    ime.keyboard.key(1, 29, 1);
    ime.sync(&mut server);
    client.sync(&mut server);
    keyboard::take(&keys);

    let candidate = ime.client.create_surface();
    let _role =
        ime.method
            .get_input_popup_surface(&candidate, &ime.client.queue.handle(), ime.log.clone());
    let image = ime.client.buffer(10, 3, wl_shm::Format::Xrgb8888);
    image.attach(&candidate);
    candidate.commit();
    ime.sync(&mut server);
    let old_candidate = ime.client.server_surface(&server, &candidate).id();
    assert!(server.state.input_popup_origin(&old_candidate).is_some());
    ime.client.disconnect(&mut server);
    client.sync(&mut server);
    assert_eq!(server.keyboard_focus(), Some(&id));
    assert!(!server.state.input_method_grabbed());
    assert!(server.state.input_popup_origin(&old_candidate).is_none());
    assert!(keyboard::take(&keys).iter().any(|event| matches!(
        event,
        keyboard::Event::Key(
            29,
            wayland_client::protocol::wl_keyboard::KeyState::Released,
            _,
            _
        )
    )));

    // A new input method announces text-input availability again. The app
    // reenables its existing object in response, without remapping or refocusing.
    take(&text_log);
    let mut replacement = Ime::new(&mut server);
    client.sync(&mut server);
    assert!(
        take(&text_log)
            .iter()
            .any(|event| matches!(event, Event::Enter(_)))
    );
    enable(&text);
    text.set_surrounding_text("existing text".into(), 13, 13);
    text.commit();
    client.sync(&mut server);
    replacement.sync(&mut server);
    let activation = take(&replacement.log);
    assert!(activation.contains(&Event::Activate));
    assert!(activation.contains(&Event::Surrounding("existing text".into(), 13, 13)));
    let candidate = replacement.client.create_surface();
    let _role = replacement.method.get_input_popup_surface(
        &candidate,
        &replacement.client.queue.handle(),
        replacement.log.clone(),
    );
    let image = replacement.client.buffer(10, 3, wl_shm::Format::Xrgb8888);
    write_pixels(&image.file, 0, &[0xff00ff00; 30]);
    image.attach(&candidate);
    candidate.commit();
    replacement.sync(&mut server);
    let new_candidate = replacement.client.server_surface(&server, &candidate).id();
    assert_ne!(old_candidate, new_candidate);
    assert!(server.state.input_popup_origin(&new_candidate).is_some());
    let mut canvas = scene::Canvas::new((80, 40), (0, 0), 1.);
    assert!(canvas.draw(&server).0.contains(&0xff00ff00));
    let _grab = replacement.grab(&mut server);
    keyboard::key(&mut server, 30, KeyState::Pressed, 2);
    keyboard::key(&mut server, 30, KeyState::Released, 3);
    replacement.sync(&mut server);
    assert!(
        take(&replacement.log)
            .iter()
            .any(|event| matches!(event, Event::Key(30, 1, _)))
    );
    take(&text_log);
    replacement.method.commit_string("recovered".into());
    replacement.method.commit(replacement.serial());
    replacement.sync(&mut server);
    client.sync(&mut server);
    assert!(take(&text_log).contains(&Event::Commit("recovered".into())));
    assert_eq!(server.keyboard_focus(), Some(&id));
}
