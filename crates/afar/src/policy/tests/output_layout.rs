use super::*;
use crate::policy::layout::{Arrangement, LayoutOperation, Progress};
use smithay::output::WeakOutput;

fn second_configuration() -> OutputConfiguration {
    OutputConfiguration {
        transform: smithay::utils::Transform::Normal,
        size: (1600, 1000).into(),
        scale: 2.,
        location: (1200, 100).into(),
        refresh_millihertz: 144_000,
    }
}

pub(super) fn second(server: &mut WaylandServer) -> WeakOutput {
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

pub(super) struct Desktop {
    pub(super) server: WaylandServer,
    pub(super) client: Client,
    pub(super) arrangement: Arrangement,
    pub(super) layout: crate::config::Layout,
    pub(super) first: WeakOutput,
    pub(super) second: WeakOutput,
    pub(super) left: [Native; 3],
    pub(super) right: [Native; 3],
}

impl Desktop {
    pub(super) fn new(layout: crate::config::Layout) -> Self {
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

    pub(super) fn operation(&mut self, source: &WindowId, operation: LayoutOperation) {
        self.arrangement
            .operation(&mut self.server, self.layout, &[0.5, 1.], source, operation)
            .unwrap();
    }

    pub(super) fn slots(&self, windows: &[Native; 3]) -> [Rectangle<i32, Logical>; 3] {
        std::array::from_fn(|index| slot(&self.server, &windows[index]))
    }
}

pub(super) fn slot(server: &WaylandServer, window: &Native) -> Rectangle<i32, Logical> {
    server.window(&window.id).unwrap().tiled_geometry().unwrap()
}

pub(super) fn settle(client: &mut Client, server: &mut WaylandServer, windows: &[&Native]) {
    client.sync(server);
    for window in windows {
        let size = slot(server, window).size;
        client.commit(server, &window.surface, (size.w, size.h));
    }
}
