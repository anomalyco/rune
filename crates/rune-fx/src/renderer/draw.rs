//! `FxRenderer` draw recording: single-layer submission and contiguous instanced batching.

use super::*;

/// Pipeline and group-1 binding identity shared by coalesced effect instances.
///
/// Every effect pipeline shares `FxRenderer`'s single `PipelineLayout` (group 0 holds frame
/// globals and the instance/table storage buffers, group 1 holds sampled textures and backdrop
/// encoding, with no dynamic offsets, vertex buffers, push constants, or scissor changes; clipping
/// runs per instance in the fragment shader).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DrawKey {
    pub(crate) kind: usize,
    pub(crate) blend: usize,
    pub(crate) bind: usize,
}

/// A contiguous half-open `[start, end)` range of prepared instances sharing one [`DrawKey`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DrawBatch {
    pub(crate) key: DrawKey,
    pub(crate) start: u32,
    pub(crate) end: u32,
}

/// Streaming coalescer for adjacent effect draws that preserves submission order.
///
/// Only extends the active batch when both [`DrawKey`] matches and `batch.end == instance`, so
/// skipped instances (such as layers filtered out by `Place`) and interleaved effects stay in
/// separate draws.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DrawBatcher {
    current: Option<DrawBatch>,
}

impl DrawBatcher {
    /// Appends `instance` with `key`, returning the preceding batch when it cannot be extended.
    #[inline]
    pub(crate) fn push(&mut self, key: DrawKey, instance: u32) -> Option<DrawBatch> {
        let Some(end) = instance.checked_add(1) else {
            return self.current.take();
        };
        let next = DrawBatch { key, start: instance, end };
        if let Some(batch) = &mut self.current {
            if batch.key == key && batch.end == instance {
                batch.end = end;
                return None;
            }
            return Some(std::mem::replace(batch, next));
        }
        self.current = Some(next);
        None
    }

    /// Flushes the trailing buffered batch, if any.
    #[inline]
    pub(crate) fn finish(self) -> Option<DrawBatch> {
        self.current
    }
}

/// Render-pass bindings that differ from the previous batch inside a single `draw_all` call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BindDiff {
    pub(crate) frame: bool,
    pub(crate) pipeline: Option<(usize, usize)>,
    pub(crate) bind: Option<usize>,
}

/// Tracks bound pipeline and bind-group indices across one `draw_all` invocation.
///
/// Never persists across calls because callers may record unrelated draws onto the same pass
/// between `FxRenderer` calls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PassState {
    frame_bound: bool,
    pipeline: Option<(usize, usize)>,
    bind: Option<usize>,
}

impl PassState {
    /// Advances state to `key` and reports which pass bindings must be updated before drawing.
    #[inline]
    pub(crate) fn transition(&mut self, key: DrawKey) -> BindDiff {
        let frame = !self.frame_bound;
        self.frame_bound = true;
        let next_pipeline = (key.kind, key.blend);
        let pipeline = if self.pipeline == Some(next_pipeline) {
            None
        } else {
            self.pipeline = Some(next_pipeline);
            Some(next_pipeline)
        };
        let bind = if self.bind == Some(key.bind) {
            None
        } else {
            self.bind = Some(key.bind);
            Some(key.bind)
        };
        BindDiff { frame, pipeline, bind }
    }
}

#[cold]
#[inline(never)]
#[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
fn missing_target_format() -> ! {
    panic!("FxRenderer::add_format first")
}

impl FxRenderer {
    /// Draw one prepared layer (no-op when it was culled).
    pub fn draw_layer(&self, pass: &mut rune_gpu::RenderPass<'_>, layer: usize) {
        self.draw_layer_in(pass, self.format, [0.0; 2], layer);
    }

    /// `draw_layer` into a pass whose target has `format` (the renderer's own, or one from
    /// `add_format`) and whose top-left pixel sits at `origin` in window device pixels: zero for
    /// the frame target, `rune::render::EffectSite::origin` inside an isolated layer. Effects are
    /// shaded in window coordinates; the viewport is shifted so they land in that target, so they
    /// take the layer's opacity, blur and clip when it composites. Resets the viewport after.
    pub fn draw_layer_in(&self, pass: &mut rune_gpu::RenderPass<'_>, format: rune_gpu::TextureFormat, origin: [f32; 2], layer: usize) {
        if self.viewport[0] == 0 || self.viewport[1] == 0 || !origin[0].is_finite() || !origin[1].is_finite() {
            return;
        }
        let Some(Some(p)) = self.prepared.get(layer) else { return };
        let Some(target) = self.pipes.target(format) else { missing_target_format() };
        let Some(bg0) = self.bg0.as_ref() else { return };
        let Some(end) = p.instance.checked_add(1) else { return };
        let shifted = origin != [0.0; 2];
        if shifted {
            pass.set_viewport(-origin[0], -origin[1], self.viewport[0] as f32, self.viewport[1] as f32, 0.0, 1.0);
        }
        pass.set_pipeline(self.pipes.get(target, p.kind, blend_index(p.blend)));
        pass.set_bind_group(0, bg0, &[]);
        pass.set_bind_group(1, self.binds.get(p.bind), &[]);
        pass.draw(0..4, p.instance..end);
        if shifted {
            pass.set_viewport(0.0, 0.0, self.viewport[0] as f32, self.viewport[1] as f32, 0.0, 1.0);
        }
    }

    /// Draw every prepared layer with `place` in order, coalescing contiguous matching instances
    /// into single instanced draws and skipping redundant pipeline and bind-group bindings.
    pub fn draw_all(&self, pass: &mut rune_gpu::RenderPass<'_>, layers: &[FxLayer], place: Option<Place>) {
        if self.viewport[0] == 0 || self.viewport[1] == 0 {
            return;
        }
        let (Some(bg0), Some(target)) = (self.bg0.as_ref(), self.pipes.target(self.format)) else {
            return;
        };
        let mut state = PassState::default();
        let mut batcher = DrawBatcher::default();
        let mut emit = |batch: DrawBatch| {
            let diff = state.transition(batch.key);
            if let Some((kind, blend)) = diff.pipeline {
                pass.set_pipeline(self.pipes.get(target, kind, blend));
            }
            if diff.frame {
                pass.set_bind_group(0, bg0, &[]);
            }
            if let Some(bind) = diff.bind {
                pass.set_bind_group(1, self.binds.get(bind), &[]);
            }
            pass.draw(0..4, batch.start..batch.end);
        };
        for (layer, prepared) in layers.iter().zip(&self.prepared) {
            if place.is_some_and(|want| want != layer.place) {
                continue;
            }
            let Some(p) = prepared else {
                continue;
            };
            let key = DrawKey { kind: p.kind, blend: blend_index(p.blend), bind: p.bind };
            if let Some(batch) = batcher.push(key, p.instance) {
                emit(batch);
            }
        }
        if let Some(batch) = batcher.finish() {
            emit(batch);
        }
    }
}
