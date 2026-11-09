use super::*;
use wl_data_device_manager::DndAction as Action;

#[test]
fn disappearing_targets_preserve_the_drag_and_disable_old_offers_before_entering_a_new_target() {
    for reason in 0..4 {
        for underneath in [false, true] {
            let mut server = server();
            let mut a = App::new(&mut server, (0, 0));
            let next_x = if underneath { 12 } else { 24 };
            let mut c = App::new(&mut server, (next_x, 0));
            let mut b = App::new(&mut server, (12, 0));
            a.focus(&mut server);
            let (source, log) = a.source(&["text/plain"]);
            source.set_actions(Action::Copy);
            start(&mut a, &mut server, Some(&source), None);
            motion(&mut server, (12.5, 0.5));
            b.client.sync(&mut server);
            let (serial, old) = dropped_offer(&b);
            old.accept(serial, Some("text/plain".into()));
            old.set_actions(Action::Copy, Action::Copy);
            b.client.sync(&mut server);
            let point = server.cursor_position();
            match reason {
                0 => {
                    b.native.surface.attach(None, 0, 0);
                    b.native.surface.commit();
                    b.client.sync(&mut server);
                }
                1 => {
                    b.native.destroy();
                    b.client.sync(&mut server);
                }
                2 => b.client.disconnect(&mut server),
                _ => {
                    assert!(server.set_window_minimized(&b.id, true));
                }
            }
            c.client.sync(&mut server);
            a.client.sync(&mut server);
            assert!(
                server.state.data_device.drag.is_some(),
                "target loss {reason} cancelled the source"
            );
            assert!(server.state.pointer.is_button_pressed(0x110));
            assert_eq!(server.cursor_position(), point);
            assert_eq!(log.lock().unwrap().cancelled, 0);
            assert_eq!(server.keyboard_focus(), Some(&a.id));
            if reason != 2 {
                let mut reader = receive(&old, "text/plain");
                b.client.sync(&mut server);
                a.client.sync(&mut server);
                assert!(
                    log.lock().unwrap().sends.is_empty(),
                    "a departed target retained data transfer authority"
                );
                assert_eq!(reader.read(&mut [0; 1]).unwrap(), 0);
            }
            if !underneath {
                assert!(c.log.lock().unwrap().entered.is_none());
                motion(&mut server, (f64::from(next_x) + 0.5, 0.5));
                c.client.sync(&mut server);
            }
            let (serial, offer) = dropped_offer(&c);
            offer.accept(serial, Some("text/plain".into()));
            offer.set_actions(Action::Copy, Action::Copy);
            c.client.sync(&mut server);
            release(&mut server);
            c.client.sync(&mut server);
            a.client.sync(&mut server);
            assert!(server.state.data_device.drag.is_none());
            assert_eq!(c.log.lock().unwrap().drops, 1);
            assert_eq!(b.log.lock().unwrap().drops, 0);
            let mut reader = receive(&offer, "text/plain");
            c.client.sync(&mut server);
            a.client.sync(&mut server);
            let (_, fd) = log.lock().unwrap().sends.pop().unwrap();
            File::from(fd)
                .write_all(b"drag survived target loss")
                .unwrap();
            let mut payload = Vec::new();
            reader.read_to_end(&mut payload).unwrap();
            assert_eq!(payload, b"drag survived target loss");
            offer.finish();
            c.client.sync(&mut server);
            a.client.sync(&mut server);
            let source = log.lock().unwrap();
            assert_eq!(
                (source.dropped, source.finished, source.cancelled),
                (1, 1, 0)
            );
        }
    }
}
