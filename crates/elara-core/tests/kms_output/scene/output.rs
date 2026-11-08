use super::*;
use elara_core::wayland::{OutputConfiguration, OutputDescription, OutputModeSet};
use wayland_client::{Proxy, protocol::wl_output};
use wayland_protocols::xdg::xdg_output::zv1::client::{
    zxdg_output_manager_v1 as manager, zxdg_output_v1 as xdg,
};

#[derive(Debug, PartialEq)]
pub(super) enum Event {
    Name(u32, String),
    Description(u32, String),
    Geometry(
        u32,
        i32,
        i32,
        wl_output::Subpixel,
        String,
        String,
        wl_output::Transform,
    ),
    Mode(u32, wl_output::Mode, i32, i32, i32),
    Position(u32, i32, i32),
    Size(u32, i32, i32),
    Scale(u32, i32),
    Done(u32),
    Enter(u32, u32),
    Leave(u32, u32),
    Removed(u32),
}

#[derive(Default)]
pub(super) struct OutputProbe {
    manager: Option<manager::ZxdgOutputManagerV1>,
    instances: Vec<(wl_output::WlOutput, Option<xdg::ZxdgOutputV1>)>,
    pub events: Vec<Event>,
}

impl OutputProbe {
    pub fn global(
        &mut self,
        registry: &wl_registry::WlRegistry,
        name: u32,
        interface: &str,
        qh: &QueueHandle<NativeState>,
    ) {
        match interface {
            "wl_output" => self.instances.push((registry.bind(name, 4, qh, ()), None)),
            "zxdg_output_manager_v1" => self.manager = Some(registry.bind(name, 3, qh, ())),
            _ => return,
        }
        if let Some(manager) = &self.manager {
            for (output, xdg) in &mut self.instances {
                if xdg.is_none() {
                    *xdg = Some(manager.get_xdg_output(output, qh, ()));
                }
            }
        }
    }

    pub fn check(
        &self,
        description: &OutputDescription,
        configuration: OutputConfiguration,
    ) -> u32 {
        let (output, xdg) = self.instances.last().unwrap();
        let oid = output.id().protocol_id();
        let xid = xdg.as_ref().unwrap().id().protocol_id();
        for id in [oid, xid] {
            assert!(
                self.events
                    .contains(&Event::Name(id, description.name.clone()))
            );
            assert!(
                self.events
                    .contains(&Event::Description(id, description.description.clone()))
            );
        }
        assert!(self.events.contains(&Event::Geometry(
            oid,
            description.physical.size.w,
            description.physical.size.h,
            match description.physical.subpixel {
                smithay::output::Subpixel::Unknown => wl_output::Subpixel::Unknown,
                smithay::output::Subpixel::None => wl_output::Subpixel::None,
                smithay::output::Subpixel::HorizontalRgb => wl_output::Subpixel::HorizontalRgb,
                smithay::output::Subpixel::HorizontalBgr => wl_output::Subpixel::HorizontalBgr,
                smithay::output::Subpixel::VerticalRgb => wl_output::Subpixel::VerticalRgb,
                smithay::output::Subpixel::VerticalBgr => wl_output::Subpixel::VerticalBgr,
            },
            String::new(),
            String::new(),
            wl_output::Transform::Normal
        )));
        let OutputModeSet::Fixed { modes, preferred } = &description.modes else {
            panic!("KMS output must describe connector modes")
        };
        for mode in modes {
            let mut flags = wl_output::Mode::empty();
            if Some(mode) == preferred.as_ref() {
                flags |= wl_output::Mode::Preferred;
            }
            if mode.size == configuration.size && mode.refresh == configuration.refresh_millihertz {
                flags |= wl_output::Mode::Current;
            }
            assert!(self.events.contains(&Event::Mode(
                oid,
                flags,
                mode.size.w,
                mode.size.h,
                mode.refresh
            )));
        }
        assert!(
            self.events
                .contains(&Event::Scale(oid, configuration.scale.ceil() as i32))
        );
        assert!(self.events.contains(&Event::Position(
            xid,
            configuration.location.x,
            configuration.location.y
        )));
        assert!(self.events.contains(&Event::Size(
            xid,
            (f64::from(configuration.size.w) / configuration.scale).round() as i32,
            (f64::from(configuration.size.h) / configuration.scale).round() as i32
        )));
        oid
    }
}

impl Dispatch<wl_output::WlOutput, ()> for NativeState {
    fn event(
        state: &mut Self,
        output: &wl_output::WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let id = output.id().protocol_id();
        state.output.events.push(match event {
            wl_output::Event::Name { name } => Event::Name(id, name),
            wl_output::Event::Description { description } => Event::Description(id, description),
            wl_output::Event::Geometry {
                physical_width,
                physical_height,
                subpixel,
                make,
                model,
                transform,
                ..
            } => Event::Geometry(
                id,
                physical_width,
                physical_height,
                subpixel.into_result().unwrap(),
                make,
                model,
                transform.into_result().unwrap(),
            ),
            wl_output::Event::Mode {
                flags,
                width,
                height,
                refresh,
            } => Event::Mode(id, flags.into_result().unwrap(), width, height, refresh),
            wl_output::Event::Scale { factor } => Event::Scale(id, factor),
            wl_output::Event::Done => Event::Done(id),
            _ => panic!("unexpected wl_output event"),
        });
    }
}
delegate_noop!(NativeState: manager::ZxdgOutputManagerV1);
impl Dispatch<xdg::ZxdgOutputV1, ()> for NativeState {
    fn event(
        state: &mut Self,
        output: &xdg::ZxdgOutputV1,
        event: xdg::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let id = output.id().protocol_id();
        state.output.events.push(match event {
            xdg::Event::Name { name } => Event::Name(id, name),
            xdg::Event::Description { description } => Event::Description(id, description),
            xdg::Event::LogicalPosition { x, y } => Event::Position(id, x, y),
            xdg::Event::LogicalSize { width, height } => Event::Size(id, width, height),
            _ => panic!("xdg-output v3 must use wl_output.done"),
        });
    }
}
impl Dispatch<wl_surface::WlSurface, ()> for NativeState {
    fn event(
        state: &mut Self,
        surface: &wl_surface::WlSurface,
        event: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let id = surface.id().protocol_id();
        state.output.events.push(match event {
            wl_surface::Event::Enter { output } => Event::Enter(id, output.id().protocol_id()),
            wl_surface::Event::Leave { output } => Event::Leave(id, output.id().protocol_id()),
            _ => panic!("unexpected native surface output event"),
        });
    }
}
