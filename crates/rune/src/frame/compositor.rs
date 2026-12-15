//! The one way every host hands a frame to an app's [`Compositor`]: the window, an overlay, the
//! web canvas, headless runs and the virtual desktop each gather the same GPU handles and
//! targets, and [`render`] builds the compositor's [`Frame`] from them.

use crate::compose::{Compositor, Frame};
use crate::render::Renderer;
use crate::runtime::Runtime;

/// What a host gathers for one compositor frame, apart from the typed runtime it draws.
pub(crate) struct CompositorArgs<'a> {
    pub device: &'a rune_gpu::Device,
    pub queue: &'a rune_gpu::Queue,
    pub encoder: &'a mut rune_gpu::CommandEncoder,
    pub target: &'a rune_gpu::TextureView,
    pub format: rune_gpu::TextureFormat,
    pub size: (u32, u32),
    pub dt: f64,
    pub update_ms: f64,
    pub ui: &'a mut Renderer,
}

/// Runs `compositor` for one frame of `rt`, returning whether it is still animating; false
/// without drawing anything when there is no compositor.
pub(crate) fn render<S: 'static>(compositor: Option<&mut (dyn Compositor<S> + 'static)>, rt: &mut Runtime<S>, args: CompositorArgs<'_>) -> bool {
    let Some(c) = compositor else { return false };
    rt.core_mut().frame.take_compositor_redraw();
    let mut f = Frame {
        device: args.device,
        queue: args.queue,
        encoder: args.encoder,
        target: args.target,
        format: args.format,
        size: args.size,
        dt: args.dt,
        update_ms: args.update_ms,
        rt,
        ui: args.ui,
    };
    c.render(&mut f);
    c.animating() || f.rt.core().frame.compositor_redraw_requested()
}
