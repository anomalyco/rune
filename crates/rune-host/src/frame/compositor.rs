//! The one way every host hands a frame to an app's [`Compositor`]: the window, an overlay, the
//! web canvas, headless runs and the virtual desktop each gather the same GPU handles and
//! targets, and [`render`] builds the compositor's [`Frame`] from them.

use crate::compose::{Compositor, Frame};
use crate::render::Renderer;
use crate::runtime::Runtime;

/// What a host gathers for one compositor frame, apart from the typed runtime it draws.
#[doc(hidden)] pub struct CompositorArgs<'a> {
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
#[doc(hidden)] pub fn render<S: 'static>(compositor: Option<&mut (dyn Compositor<S> + 'static)>, rt: &mut Runtime<S>, args: CompositorArgs<'_>) -> bool {
    let Some(c) = compositor else { return false };
    rt.core_mut().frame.take_compositor_redraw();
    // Ensure every host exposes current effect slices before `Compositor::render` (matching
    // native `prepare_gpu_resources_with`; identical or empty re-syncs skip cloning).
    super::host_step::sync_effect_slices(args.ui, rt.core());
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

/// What a CPU-first host gathers for one CPU compositor frame, apart from the typed runtime.
#[doc(hidden)] pub struct CpuCompositorArgs<'a> {
    pub painter: &'a mut crate::render::cpu_boot::CpuPainter,
    pub pixels: &'a mut [u8],
    pub size: (u32, u32),
    pub stride: usize,
    pub lcd: bool,
    pub degraded: bool,
    pub dt: f64,
    pub update_ms: f64,
}

/// Result of one [`render_cpu`] compositor turn.
#[doc(hidden)] pub struct CpuCompositorOutcome {
    pub painted: Result<crate::render::cpu_boot::Painted, crate::render::cpu_boot::NeedsGpu>,
    pub animating: bool,
}

/// Runs `compositor` on the CPU for one frame of `rt`, returning its paint outcome and whether
/// the compositor requests another frame.
#[doc(hidden)] pub fn render_cpu<S: 'static>(
    compositor: Option<&mut (dyn Compositor<S> + 'static)>,
    rt: &mut Runtime<S>,
    args: CpuCompositorArgs<'_>,
) -> CpuCompositorOutcome {
    let Some(c) = compositor else {
        return CpuCompositorOutcome {
            painted: Err(crate::render::cpu_boot::NeedsGpu::Effect),
            animating: false,
        };
    };
    rt.core_mut().frame.take_compositor_redraw();
    let mut f = crate::compose::CpuFrame::new(
        args.painter,
        args.pixels,
        args.size,
        args.stride,
        args.lcd,
        args.degraded,
        args.dt,
        args.update_ms,
        rt,
    );
    c.render_cpu(&mut f);
    let animating = c.animating() || f.rt.core().frame.compositor_redraw_requested();
    let painted = f.finish();
    CpuCompositorOutcome { painted, animating }
}
