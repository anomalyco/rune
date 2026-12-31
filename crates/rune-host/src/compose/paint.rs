//! Frame UI preparation and default draw helpers built on [`crate::Runtime::paint_buffers_mut`].

#![forbid(unsafe_code)]

use super::Frame;
use crate::frame::stage::{FrameStage, StageGuard};
use crate::render::{Instance, Renderer};
use crate::runtime::{PreparedUiConsume, RuntimeCore};

/// Glyph-atlas and cached-layer residency counters captured before an upload call so a mid-prepare
/// eviction invalidates retained text/paint caches before the next frame.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct AtlasPrepareBefore {
    #[doc(hidden)] pub clock: u64,
    #[doc(hidden)] pub outlines: u64,
    #[doc(hidden)] pub resets: u64,
    #[doc(hidden)] pub caches: usize,
}

impl AtlasPrepareBefore {
    #[inline]
    #[doc(hidden)] pub fn capture(rt: &RuntimeCore) -> Self {
        Self {
            clock: rt.text.atlas.clock(),
            outlines: rt.text.atlas.outlines.generation(),
            resets: rt.text.atlas.resets(),
            caches: rt.text.atlas.resident_caches.len(),
        }
    }

    #[inline]
    fn evicted(self, rt: &RuntimeCore) -> bool {
        rt.text.atlas.clock() != self.clock
            || rt.text.atlas.outlines.generation() != self.outlines
            || rt.text.atlas.resets() != self.resets
            || rt.text.atlas.resident_caches.len() < self.caches
    }

    #[inline]
    #[doc(hidden)] pub fn invalidate_if_evicted(self, rt: &mut RuntimeCore) {
        if self.evicted(rt) {
            rt.invalidate_rendered_text();
        }
    }
}

/// Reconciled default UI render pass shared by [`Frame::draw_ui`] and host `draw_ui`: consumes any
/// staged one-shot retained pose operation (validating content revision and single-layer identity
/// on the runtime side and committing the presenter arm strictly after drawing), or falls back to
/// syncing frame effects, uploading glyph atlas + instances, and encoding the full UI pass.
#[inline]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn draw_default_ui(
    renderer: &mut Renderer,
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    encoder: &mut rune_gpu::CommandEncoder,
    target: &rune_gpu::TextureView,
    rt: &mut RuntimeCore,
    size: (u32, u32),
    clear: [f32; 4],
) {
    renderer.core.disarm_damage_if_target_differs(size, clear);
    let ui_paint = rt.upload_baseline_paint(true);
    let len = rt.instances.len();
    match rt.frame.take_default_ui_prepared(
        renderer.core.prepare_seq(),
        size,
        clear,
        renderer.fade_stops(),
        renderer.srgb_blend(),
        ui_paint,
        len,
        |baseline_paint| renderer.core.matches_prepared_ui_baseline(baseline_paint, len),
    ) {
        PreparedUiConsume::Ready => {
            renderer.set_spatial_nodes(rt.spatial_nodes());
            renderer.draw(encoder, target, clear);
            return;
        }
        PreparedUiConsume::TargetMismatch => {
            renderer.core.disarm_damage();
        }
        PreparedUiConsume::NotPrepared | PreparedUiConsume::UploadChanged => {}
    }
    {
        let _upload = StageGuard::enter(FrameStage::Upload);
        renderer.set_fade_stops(rt.fade_stops());
        renderer.set_dither(rt.dither());
        crate::frame::host_step::sync_effect_slices(renderer, rt);
        renderer.set_spatial_nodes(crate::frame::host_step::flat_fallback_spatial_nodes(rt));
        let before = AtlasPrepareBefore::capture(rt);
        let paint = rt.paint_buffers_mut();
        renderer.prepare_ui(device, queue, paint.atlas, paint.instances, size);
        if before.evicted(rt) {
            rt.invalidate_rendered_text();
            if renderer.armed() && renderer.has_active_spatial_nodes() {
                renderer.core.disarm_damage();
            }
        }
    }
    renderer.draw(encoder, target, clear);
}

impl<S: 'static> Frame<'_, S> {
    /// Syncs [`Self::fade_stops`] and `effect_backdrops`, and uploads this frame's laid-out UI
    /// instances and glyph atlas into [`Self::ui`] via [`Renderer::prepare`](crate::render::Renderer::prepare).
    ///
    /// Every host (including native, web, overlay, mobile, and headless) syncs the frame's effect
    /// slices (element shaders, layer masks, layer motion blurs, scroll-fade blurs, drop shadows,
    /// backdrop filters, presence blur cohort, and effect backdrops) into [`Self::ui`] before
    /// invoking [`Compositor::render`](crate::Compositor::render). Calling `f.prepare_ui()`
    /// followed by [`Renderer::draw_with`](crate::render::Renderer::draw_with) or
    /// [`Renderer::draw_with_backdrop`](crate::render::Renderer::draw_with_backdrop) is therefore
    /// the supported way to paint `El::effect` slots while keeping `El::shader` and other layer
    /// effects active across platforms without reading `#[doc(hidden)]` slices from [`Self::rt`].
    ///
    /// Unlike [`Self::draw_ui`], `prepare_ui` itself does not re-sync element shaders, layer
    /// masks, or layer motion blurs (preserving any explicit override set on [`Self::ui`] inside
    /// [`Compositor::render`](crate::Compositor::render)), does not run the default-pass
    /// `Renderer::prepare_ui` path, and does not encode a render pass. Call [`Self::draw_ui`] when
    /// you want Rune's full default pass (or after mutating [`Self::rt`] inside
    /// [`Compositor::render`](crate::Compositor::render) or constructing a [`Frame`] directly).
    ///
    /// When you also need simultaneous access to `f.rt.state`, `marks`, `surfaces`, or `images`
    /// alongside `f.ui` or `f.encoder`, call
    /// [`Runtime::paint_buffers_mut`](crate::Runtime::paint_buffers_mut) or
    /// [`Runtime::split_state_and_paint_mut`](crate::Runtime::split_state_and_paint_mut) on `f.rt`
    /// directly so only `f.rt` is borrowed.
    #[inline]
    pub fn prepare_ui(&mut self) {
        self.rt.core_mut().frame.clear_default_ui_prepared();
        let _upload = StageGuard::enter(FrameStage::Upload);
        self.ui.set_fade_stops(self.rt.fade_stops());
        self.ui.set_dither(self.rt.dither());
        self.ui.set_effect_backdrops(self.rt.effect_backdrops());
        self.ui.set_spatial_nodes(self.rt.spatial_nodes());
        let before = AtlasPrepareBefore::capture(self.rt.core());
        let paint = self.rt.paint_buffers_mut();
        self.ui.prepare(
            self.device,
            self.queue,
            paint.atlas,
            paint.instances,
            self.size,
        );
        before.invalidate_if_evicted(self.rt.core_mut());
    }

    /// Uploads custom instance `lists` back to back into [`Self::ui`] via
    /// [`Renderer::prepare_lists`](crate::render::Renderer::prepare_lists), syncing
    /// [`Self::fade_stops`] and borrowing [`Self::rt`]'s glyph atlas through
    /// [`Runtime::paint_buffers_mut`](crate::Runtime::paint_buffers_mut).
    #[inline]
    pub fn prepare_ui_lists(&mut self, lists: &[&[Instance]]) -> Vec<std::ops::Range<u32>> {
        self.rt.core_mut().frame.clear_default_ui_prepared();
        let _upload = StageGuard::enter(FrameStage::Upload);
        self.ui.set_fade_stops(self.rt.fade_stops());
        self.ui.set_dither(self.rt.dither());
        self.ui.set_effect_backdrops(&[]);
        self.ui.set_spatial_nodes(self.rt.spatial_nodes());
        let before = AtlasPrepareBefore::capture(self.rt.core());
        let paint = self.rt.paint_buffers_mut();
        let out = self
            .ui
            .prepare_lists(self.device, self.queue, paint.atlas, lists, self.size);
        before.invalidate_if_evicted(self.rt.core_mut());
        out
    }

    /// The default frame: every instance into the target, cleared to the window colour.
    #[inline]
    pub fn draw_ui(&mut self) {
        let clear = self.rt.core().clear_color_for([self.size.0 as f32, self.size.1 as f32]);
        draw_default_ui(
            self.ui,
            self.device,
            self.queue,
            self.encoder,
            self.target,
            self.rt.core_mut(),
            self.size,
            clear,
        );
    }
}
