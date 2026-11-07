use elara_core::wayland::WaylandServer;

pub(super) fn reconcile_windows(server: &mut WaylandServer, active: bool) {
    let Some(output) = server.output_configuration() else {
        return;
    };
    let area = output
        .size
        .to_f64()
        .to_logical(output.scale)
        .to_i32_round::<i32>();
    let pending: Vec<_> = server
        .windows()
        .filter(|window| window.is_mapped() && window.location().is_none())
        .map(|window| (window.id().clone(), window.geometry().unwrap().size))
        .collect();
    for (id, size) in pending {
        server.place_window(
            &id,
            (
                ((area.w - size.w) / 2).max(0),
                ((area.h - size.h) / 2).max(0),
            )
                .into(),
        );
        if active {
            server.set_keyboard_focus(Some(&id));
        }
    }
    if active && server.keyboard_focus().is_none() {
        let first = server
            .stacked_windows()
            .next()
            .map(|window| window.id().clone());
        if let Some(first) = first {
            server.set_keyboard_focus(Some(&first));
        }
    }
}

pub(super) fn focus_click(server: &mut WaylandServer) {
    if !server.pointer_grabbed()
        && let Some(point) = server.cursor_position()
        && let Some(hit) = server.window_under(point)
        && server.pointer_focus() == Some(hit.surface)
    {
        server.set_keyboard_focus(Some(&hit.window));
        server.raise_window(&hit.window);
    }
}
