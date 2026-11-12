use std::cell::RefCell;

use super::*;
use smithay::backend::renderer::{BlitFrame, Frame, FrameContext, TextureFilter};

struct OffscreenPass {
    id: Id,
    scratch: RefCell<GlesTexture>,
    pixels: RefCell<Vec<u8>>,
}

impl Element for OffscreenPass {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        CommitCounter::default()
    }

    fn src(&self) -> Rectangle<f64, Buffer> {
        Rectangle::from_size((4., 4.).into())
    }

    fn geometry(&self, _: Scale<f64>) -> Rectangle<i32, Physical> {
        Rectangle::from_size((4, 4).into())
    }
}

impl RenderElement<GlesRenderer> for OffscreenPass {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        _: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        _: &[Rectangle<i32, Physical>],
        _: &[Rectangle<i32, Physical>],
        _: Option<&UserDataMap>,
    ) -> Result<(), GlesError> {
        let mut scratch = self.scratch.borrow_mut();
        let rect = Rectangle::from_size((4, 4).into());
        frame.clear(Color32F::new(1., 0., 0., 1.), &[dst])?;
        {
            let mut guard = frame.renderer();
            let renderer = guard.as_mut();
            let mut target = renderer.bind(&mut *scratch)?;
            let mut offscreen = renderer.render(&mut target, (4, 4).into(), Transform::Normal)?;
            offscreen.clear(Color32F::new(0., 0., 1., 1.), &[rect])?;
            drop(offscreen.finish()?);
        }
        // Resuming the window frame must restore its drawable, not just FBO 0.
        frame.clear(Color32F::new(0., 1., 0., 1.), &[dst])?;
        let raw = frame
            .transformation()
            .transform_rect_in(dst, &frame.output_size());
        let mut target = {
            let mut guard = frame.renderer();
            guard.as_mut().bind(&mut *scratch)?
        };
        drop(frame.blit_to(&mut target, raw, rect, TextureFilter::Nearest)?);
        drop(target);
        {
            let mut guard = frame.renderer();
            let renderer = guard.as_mut();
            let target = renderer.bind(&mut *scratch)?;
            let mapping = renderer.copy_framebuffer(
                &target,
                Rectangle::from_size((4, 4).into()),
                Fourcc::Abgr8888,
            )?;
            *self.pixels.borrow_mut() = renderer.map_texture(&mapping)?.to_vec();
        }
        Ok(())
    }
}

pub(super) fn check(output: &mut NestedOutput) {
    let pass = OffscreenPass {
        id: Id::new(),
        scratch: RefCell::new(
            output
                .renderer()
                .create_buffer(Fourcc::Abgr8888, (4, 4).into())
                .unwrap(),
        ),
        pixels: RefCell::new(Vec::new()),
    };
    let result = output
        .render(std::slice::from_ref(&pass), Color32F::new(0., 0., 0., 1.))
        .unwrap()
        .unwrap();
    result.sync.wait().unwrap();
    assert_eq!(
        pass.pixels.borrow().as_slice(),
        [0, 255, 0, 255].repeat(16),
        "EGL window drawing or capture was lost after an offscreen frame"
    );
    output.invalidate();
}
