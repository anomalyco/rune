use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

use super::plan::{Disposition, Planned};
use super::*;

const ENCODE_PENDING: u8 = 0;
const ENCODE_SUBMITTED: u8 = 1;
const ENCODE_COMPLETED: u8 = 2;
const ENCODE_DROPPED: u8 = 3;

/// Stable non-zero identity of a live `wgpu::CommandEncoder` (proxied to its backend handle via
/// `wgpu::CommandEncoder::hash`, invariant when moved by value into `Renderer::submit`).
#[inline]
pub fn encoder_key(encoder: &wgpu::CommandEncoder) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    encoder.hash(&mut h);
    let key = h.finish();
    if key == 0 { 1 } else { key }
}

struct EncodeToken {
    encoder_key: u64,
    state: AtomicU8,
}

struct EncodeDropGuard {
    token: Arc<EncodeToken>,
    unsubmitted: Arc<AtomicU32>,
    drop_gen: Arc<AtomicU64>,
    completed: bool,
}

impl EncodeDropGuard {
    #[inline]
    fn complete(&mut self) {
        self.completed = true;
        if self
            .token
            .state
            .compare_exchange(ENCODE_PENDING, ENCODE_COMPLETED, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            self.unsubmitted.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

impl Drop for EncodeDropGuard {
    fn drop(&mut self) {
        if self
            .token
            .state
            .compare_exchange(ENCODE_PENDING, ENCODE_DROPPED, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            self.unsubmitted.fetch_sub(1, Ordering::AcqRel);
        }
        if !self.completed {
            self.drop_gen.fetch_add(1, Ordering::AcqRel);
        }
    }
}

/// Tracks uncached isolated layer renders per `CommandEncoder` so `Renderer::before_submit`
/// confirms ONLY targets encoded into that exact encoder and fails closed while any other encoder
/// carrying an uncached layer pass remains held or drops unsubmitted.
pub struct EncodeTracker {
    has_pending: AtomicBool,
    pending: Mutex<Vec<Arc<EncodeToken>>>,
    unsubmitted: Arc<AtomicU32>,
    drop_gen: Arc<AtomicU64>,
}

impl Default for EncodeTracker {
    fn default() -> Self {
        Self {
            has_pending: AtomicBool::new(false),
            pending: Mutex::new(Vec::new()),
            unsubmitted: Arc::new(AtomicU32::new(0)),
            drop_gen: Arc::new(AtomicU64::new(1)),
        }
    }
}

impl EncodeTracker {
    #[inline]
    pub fn drop_gen(&self) -> u64 {
        self.drop_gen.load(Ordering::Acquire)
    }

    #[inline]
    pub fn has_unsubmitted(&self) -> bool {
        self.unsubmitted.load(Ordering::Acquire) != 0
    }

    /// Registers one encoder that recorded uncached layer passes and attaches its completion/drop
    /// guard to `encoder.on_submitted_work_done`.
    pub fn record_encoder(&self, encoder: &mut wgpu::CommandEncoder, key: u64) {
        let token = Arc::new(EncodeToken {
            encoder_key: key,
            state: AtomicU8::new(ENCODE_PENDING),
        });
        self.unsubmitted.fetch_add(1, Ordering::AcqRel);
        {
            let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            pending.retain(|t| t.state.load(Ordering::Acquire) == ENCODE_PENDING);
            pending.push(Arc::clone(&token));
            self.has_pending.store(true, Ordering::Release);
        }
        let mut guard = EncodeDropGuard {
            token,
            unsubmitted: Arc::clone(&self.unsubmitted),
            drop_gen: Arc::clone(&self.drop_gen),
            completed: false,
        };
        encoder.on_submitted_work_done(move || {
            guard.complete();
        });
    }

    /// Confirms ONLY targets encoded into `encoder`, clearing any other pending target tokens.
    /// Steady frames with no pending uncached layer encodes return after one atomic load.
    pub fn confirm_submit(&self, encoder: &wgpu::CommandEncoder, targets: &[Option<Target>]) {
        if !self.has_pending.load(Ordering::Acquire) {
            return;
        }
        let key = encoder_key(encoder);
        let mut matched = false;
        {
            let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            pending.retain(|tok| {
                let st = tok.state.load(Ordering::Acquire);
                if st != ENCODE_PENDING {
                    return false;
                }
                if tok.encoder_key == key {
                    if tok
                        .state
                        .compare_exchange(
                            ENCODE_PENDING,
                            ENCODE_SUBMITTED,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        )
                        .is_ok()
                    {
                        self.unsubmitted.fetch_sub(1, Ordering::AcqRel);
                        matched = true;
                    }
                    return false;
                }
                true
            });
            self.has_pending.store(!pending.is_empty(), Ordering::Release);
        }
        for t in targets.iter().flatten() {
            if matched
                && t.pending_encoder
                    .compare_exchange(key, 0, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
            {
                t.confirmed.store(true, Ordering::Release);
            } else if t.pending_encoder.swap(0, Ordering::AcqRel) != 0 {
                t.confirmed.store(false, Ordering::Release);
            }
        }
    }

    /// Clears stale unsubmitted target encode tokens at `prepare` time and prunes finished guards.
    pub fn clear_unsubmitted(&mut self, targets: &mut [Option<Target>]) {
        for t in targets.iter_mut().flatten() {
            if t.pending_encoder.swap(0, Ordering::AcqRel) != 0 {
                t.confirmed.store(false, Ordering::Release);
            }
        }
        if self.has_pending.load(Ordering::Acquire) {
            let pending = self.pending.get_mut().unwrap_or_else(|e| e.into_inner());
            pending.retain(|tok| tok.state.load(Ordering::Acquire) == ENCODE_PENDING);
            self.has_pending.store(!pending.is_empty(), Ordering::Release);
        }
    }
}

impl Layers {
    /// Summarizes how the `Kind::Layer` starting at instance index `begin` writes into its
    /// enclosing pass, for `backdrop_blur` batch dependency planning.
    pub fn layer_step_at(&self, begin: u32) -> Option<backdrop_blur::LayerStep> {
        let index = self.plan.binary_search_by_key(&begin, |l| l.begin).ok()?;
        let l = self.plan[index];
        if l.end < begin { return None; }
        let disposition = self.planner.dispositions.get(index).copied().unwrap_or(Disposition::Skip);
        match disposition {
            Disposition::Skip => Some(backdrop_blur::LayerStep::Skip { end: l.end }),
            Disposition::Inline => Some(backdrop_blur::LayerStep::Inline),
            Disposition::Render { rect, .. } | Disposition::Cached { rect, .. } | Disposition::Tiled { rect } | Disposition::ScrollFadeBlur { rect } => {
                let has_backing = if matches!(disposition, Disposition::Tiled { .. }) {
                    self.tiled.get(index).is_some_and(|al| !al.tiles.is_empty())
                } else if matches!(disposition, Disposition::ScrollFadeBlur { .. }) {
                    self.scroll_fade_blur.get(index).is_some()
                } else {
                    self.targets.get(index).and_then(Option::as_ref).is_some()
                };
                if !has_backing {
                    return Some(backdrop_blur::LayerStep::Skip { end: l.end });
                }
                let grow = shader_consts::GROW_FLAT;
                let rx = l.motion_blur_reach[0];
                let ry = l.motion_blur_reach[1];
                let raw = [rect[0] - grow - rx, rect[1] - grow - ry, rect[0] + rect[2] + grow + rx, rect[1] + rect[3] + grow + ry];
                let turned = match l.turn {
                    Some(lt) => lt.forward_bounds(raw),
                    None => raw,
                };
                if !turned.iter().all(|v| v.is_finite()) || !l.clip.iter().all(|v| v.is_finite()) {
                    return Some(backdrop_blur::LayerStep::Barrier);
                }
                if !(l.clip[2] > l.clip[0] && l.clip[3] > l.clip[1]) {
                    return Some(backdrop_blur::LayerStep::Skip { end: l.end });
                }
                let bounds = [
                    turned[0].max(l.clip[0] - 1.0),
                    turned[1].max(l.clip[1] - 1.0),
                    turned[2].min(l.clip[2] + 1.0),
                    turned[3].min(l.clip[3] + 1.0),
                ];
                if bounds[2] <= bounds[0] || bounds[3] <= bounds[1] {
                    Some(backdrop_blur::LayerStep::Skip { end: l.end })
                } else {
                    Some(backdrop_blur::LayerStep::Composite { end: l.end, bounds })
                }
            }
        }
    }
}

impl Renderer {
    /// Encode isolated scopes before opening a compositor render pass that calls `draw_range`.
    /// `draw`/`draw_timed` do this automatically. Contents are redrawn each presentation so newly
    /// latched native surfaces stay live; textures, not content, are pooled.
    pub fn encode_layers(&self, encoder: &mut wgpu::CommandEncoder) {
        self.encode_layers_timed(encoder, None, &mut |_, _| {});
    }

    /// `encode_layers` that calls `hook` at each effect slot inside an isolated layer, in painter
    /// order within that layer's pass. The layer's opacity, blur, dissolve and clip then apply to
    /// whatever the hook drew when the layer composites. Slots outside any layer are reached by
    /// `draw_range_with` or `draw_with`.
    pub fn encode_layers_with(&self, encoder: &mut wgpu::CommandEncoder, hook: &mut EffectHook<'_>) {
        self.encode_layers_timed(encoder, None, &mut |phase, site| {
            if let EffectPhase::Draw(pass) = phase { hook(pass, site); }
        });
    }

    /// `encode_layers_with` that also calls `hook(EffectPhase::Backdrop(encoder), site)` outside
    /// the render pass at each backdrop slot (`El::effect_backdrop(true)`) inside an isolated
    /// layer, right after copying the layer's target up to that slot into `EffectSite::backdrop`
    /// and before re-opening the layer's pass for `EffectPhase::Draw(pass)`.
    pub fn encode_layers_with_backdrop(&self, encoder: &mut wgpu::CommandEncoder, hook: &mut EffectBackdropHook<'_>) {
        self.encode_layers_timed(encoder, None, hook);
    }

    /// Resolves which pass will draw effect slot at instance index `at`, returning `None` when an
    /// enclosing layer is skipped or reuses a cached texture. Returns `(target, inline_clip)`,
    /// where `target` is `Some(layer_idx)` for an isolated layer pass or `None` for the main frame
    /// pass, and `inline_clip` is the intersection of any enclosing inline layer clips in window
    /// device pixels.
    pub fn effect_target(&self, at: u32) -> Option<(Option<usize>, Option<[f32; 4]>)> {
        let mut layer = self.layers.plan.iter().rposition(|l| at > l.begin && at < l.end);
        let mut clip: Option<[f32; 4]> = None;
        while let Some(index) = layer {
            let l = self.layers.plan[index];
            let disposition = self.layers.planner.dispositions.get(index).copied().unwrap_or(Disposition::Skip);
            match disposition {
                Disposition::Skip | Disposition::Cached { .. } | Disposition::Tiled { .. } => return None,
                Disposition::ScrollFadeBlur { .. } => { layer = l.parent; }
                Disposition::Render { .. } => {
                    if self.layers.targets[index].is_some() {
                        return Some((Some(index), clip));
                    }
                    return None;
                }
                Disposition::Inline => {
                    if l.clip != NO_CLIP {
                        let next = match clip {
                            Some(c) => [c[0].max(l.clip[0]), c[1].max(l.clip[1]), c[2].min(l.clip[2]), c[3].min(l.clip[3])],
                            None => l.clip,
                        };
                        if !(next[2] > next[0] && next[3] > next[1]) {
                            return None;
                        }
                        clip = Some(next);
                    }
                    layer = l.parent;
                }
            }
        }
        Some((None, clip))
    }

    /// Whether `target` (an isolated layer pass) runs an `El::shader` pass on its contents.
    pub fn layer_has_shader(&self, target: Option<usize>) -> bool {
        target.is_some_and(|p| {
            self.layers.plan.get(p).is_some_and(|l| l.shader.is_some())
                || self.layers.targets.get(p).and_then(Option::as_ref).is_some_and(|t| t.shader.as_ref().is_some_and(|s| s.active()))
        })
    }

    /// Origin and size of a pass's target: a layer's bounds, or the frame viewport.
    pub fn target_frame(&self, target: Option<usize>) -> ([f32; 2], [u32; 2]) {
        match target {
            Some(index) => {
                let b = self.layers.planner.dispositions.get(index).map_or([0.0; 4], |d| d.rect());
                ([b[0], b[1]], [b[2] as u32, b[3] as u32])
            }
            None => ([0.0, 0.0], [self.layers.viewport.0, self.layers.viewport.1]),
        }
    }

    pub fn encode_layers_timed(&self, encoder: &mut wgpu::CommandEncoder, timestamps: Option<&wgpu::RenderPassTimestampWrites<'_>>, hook: &mut EffectBackdropHook<'_>) {
        self.layers.cache_render_pending.store(false, std::sync::atomic::Ordering::Relaxed);
        #[cfg(any(test, feature = "test-hooks"))]
        self.layers.tiled.drawn_instances.store(0, std::sync::atomic::Ordering::Relaxed);
        self.flush_uploads(encoder);
        let mut first = true;
        let mut enc_key = 0u64;
        for (index, l) in self.layers.plan.iter().enumerate().rev() {
            let disposition = self.layers.planner.dispositions.get(index).copied().unwrap_or(Disposition::Skip);
            if matches!(disposition, Disposition::ScrollFadeBlur { .. }) {
                self.encode_scroll_fade_blur_layer(encoder, index, &mut first, timestamps);
                continue;
            }
            if matches!(disposition, Disposition::Tiled { .. }) {
                let Some(al) = self.layers.tiled.get(index) else { continue };
                for tile in &al.tiles {
                    if !tile.needs_render { continue; }
                    self.layer_encode_passes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("tiled cache"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &tile.target.view, depth_slice: None, resolve_target: None,
                            ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                        })], depth_stencil_attachment: None,
                        timestamp_writes: if first { timestamps.map(|t| wgpu::RenderPassTimestampWrites {
                            query_set: t.query_set, beginning_of_pass_write_index: t.beginning_of_pass_write_index,
                            end_of_pass_write_index: None,
                        }) } else { None },
                        occlusion_query_set: None, multiview_mask: None,
                    });
                    first = false;
                    pass.set_viewport(0.0, 0.0, tile.rect[2], tile.rect[3], 0.0, 1.0);
                    self.draw_tile_range(
                        &mut pass, self.layer_format(), l.begin + 1..l.end, index, &tile.target,
                        &tile.visible_runs,
                        [tile.rect[0], tile.rect[1]], [tile.rect[2] as u32, tile.rect[3] as u32], None,
                    );
                }
                continue;
            }
            if !matches!(disposition, Disposition::Render { .. }) { continue; }
            let Some(target) = &self.layers.targets[index] else { continue };
            if target.skip_render { continue; }
            let rect = disposition.rect();
            let draw_view = target.shader.as_ref().filter(|s| s.active()).map_or(&target.view, |s| &s.view);
            self.layer_encode_passes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("isolated group"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: draw_view, depth_slice: None, resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })], depth_stencil_attachment: None,
                timestamp_writes: if first { timestamps.map(|t| wgpu::RenderPassTimestampWrites {
                    query_set: t.query_set, beginning_of_pass_write_index: t.beginning_of_pass_write_index,
                    end_of_pass_write_index: None,
                }) } else { None },
                occlusion_query_set: None, multiview_mask: None,
            }).forget_lifetime();
            first = false;
            pass.set_viewport(0.0, 0.0, rect[2], rect[3], 0.0, 1.0);
            let mut active = ActivePass::owned(pass, encoder, draw_view);
            self.draw_layer_range(&mut active, self.layer_format(), l.begin + 1..l.end, Some(index), hook);
            drop(active);
            if let Some(shader) = target.shader.as_ref().filter(|s| s.active()) {
                self.layers.element_shaders.as_ref().unwrap().encode(encoder, shader, &target.view);
            }
            if let Some(blur) = &target.blur {
                self.layers.blur.as_ref().unwrap().encode(encoder, blur, &target.view);
            }
            if matches!(disposition, Disposition::Render { cache: None, .. }) {
                if enc_key == 0 {
                    enc_key = encoder_key(encoder);
                }
                target.confirmed.store(false, Ordering::Release);
                target.encoded_drop_gen.store(self.layers.encode_tracker.drop_gen(), Ordering::Release);
                target.pending_encoder.store(enc_key, Ordering::Release);
            }
        }
        if enc_key != 0 {
            self.layers.encode_tracker.record_encoder(encoder, enc_key);
        }
    }

    pub fn layer_composite_pipeline(&self, format: wgpu::TextureFormat) -> &wgpu::RenderPipeline {
        #[cfg(feature = "frame-profile")]
        let allowed = super::super::pinned_forced() != Some(false);
        #[cfg(not(feature = "frame-profile"))]
        let allowed = true;
        if allowed && format == self.format
            && let Some(p) = self.pinned.as_deref().and_then(|p| p.get(variant::PINNED_SLOT_LAYER)).and_then(Option::as_ref)
        {
            return p;
        }
        &self.layers.pipelines.iter().find(|(f, _)| *f == format).expect("Renderer::add_format first").1
    }

    pub fn draw_layer_range(&self, pass: &mut ActivePass<'_, '_>, format: wgpu::TextureFormat, range: Range<u32>, target: Option<usize>, hook: &mut EffectBackdropHook<'_>) {
        let mut cursor = range.start;
        for (index, l) in self.layers.plan.iter().enumerate() {
            if l.begin < cursor || l.begin >= range.end { continue; }
            assert!(l.end < range.end, "draw_range must not split a layer scope");
            self.draw_plain(pass, format, cursor..l.begin, target, true, hook);
            let disposition = self.layers.planner.dispositions.get(index).copied().unwrap_or(Disposition::Skip);
            if let (Disposition::Render { .. } | Disposition::Cached { .. }, Some(t)) = (disposition, &self.layers.targets[index]) {
                let blend_mode = if !l.blend_mode.is_normal() {
                    l.blend_mode
                } else {
                    BlendMode::from(self.layer_blend(target))
                };
                if let Some(mb_idx) = l.motion_blur {
                    self.draw_motion_blur_layer(pass, format, blend_mode, t, mb_idx);
                } else if let Some(mask_idx) = l.mask {
                    self.draw_masked_layer(pass, format, blend_mode, t, mask_idx);
                } else if matches!(l.turn, Some(LayerTransform::Affine(_) | LayerTransform::Perspective(_))) {
                    if let Some(pipeline) = self.layers.affine.as_ref().and_then(|a| a.get(format, blend_mode)) {
                        if let Some(quad) = self.layers.slabs.quad_slice(t.slab_slot.index()) {
                            pass.set_pipeline(pipeline);
                            pass.set_bind_group(0, &t.composite, &[]);
                            pass.set_vertex_buffer(0, quad);
                            pass.draw(0..4, 0..1);
                        }
                    } else {
                        debug_assert!(false, "prepared affine layer composite pipeline");
                    }
                } else if !l.blend_mode.is_normal() {
                    if let Some((_, _, pipeline)) = self.layers.blend_pipelines.iter().find(|(f, m, _)| *f == format && *m == blend_mode) {
                        if let Some(quad) = self.layers.slabs.quad_slice(t.slab_slot.index()) {
                            pass.set_pipeline(pipeline);
                            pass.set_bind_group(0, &t.composite, &[]);
                            pass.set_vertex_buffer(0, quad);
                            pass.draw(0..4, 0..1);
                        }
                    } else {
                        debug_assert!(false, "prepared blend mode layer composite pipeline");
                    }
                } else {
                    let pipeline = if self.layer_blend(target) == Blend::PlusLighter {
                        &self.layers.additive.as_ref().expect("prepared dissolve").1
                    } else { self.layer_composite_pipeline(format) };
                    if let Some(quad) = self.layers.slabs.quad_slice(t.slab_slot.index()) {
                        pass.set_pipeline(pipeline);
                        pass.set_bind_group(0, &t.composite, &[]);
                        pass.set_vertex_buffer(0, quad);
                        pass.draw(0..4, 0..1);
                    }
                }
            } else if matches!(disposition, Disposition::ScrollFadeBlur { .. }) {
                self.draw_scroll_fade_blur_layer(pass, format, index, target, hook);
            } else if let (Disposition::Tiled { .. }, Some(al)) = (disposition, self.layers.tiled.get(index))
                && !al.tiles.is_empty()
            {
                let pipeline = if self.layer_blend(target) == Blend::PlusLighter {
                    &self.layers.additive.as_ref().expect("prepared dissolve").1
                } else { self.layer_composite_pipeline(format) };
                pass.set_pipeline(pipeline);
                for tile in &al.tiles {
                    if let Some(quad) = self.layers.slabs.quad_slice(tile.target.slab_slot.index()) {
                        pass.set_bind_group(0, &tile.target.composite, &[]);
                        pass.set_vertex_buffer(0, quad);
                        pass.draw(0..4, 0..1);
                    }
                }
            } else if disposition == Disposition::Inline {
                // An opaque group that needs no target, or any group while layers can't isolate
                // (`breaker`).
                if l.clip != NO_CLIP {
                    let (origin, size) = self.target_frame(target);
                    let (cx0, cy0) = (l.clip[0].max(origin[0]), l.clip[1].max(origin[1]));
                    let (cx1, cy1) = (l.clip[2].min(origin[0] + size[0] as f32), l.clip[3].min(origin[1] + size[1] as f32));
                    if cx1 > cx0 && cy1 > cy0 {
                        let (mut x0, mut y0) = (
                            ((cx0 - origin[0]).floor().clamp(0.0, size[0] as f32)) as u32,
                            ((cy0 - origin[1]).floor().clamp(0.0, size[1] as f32)) as u32,
                        );
                        let (mut x1, mut y1) = (
                            ((cx1 - origin[0]).ceil().clamp(0.0, size[0] as f32)) as u32,
                            ((cy1 - origin[1]).ceil().clamp(0.0, size[1] as f32)) as u32,
                        );
                        // Inside an enclosing inline clip: both apply.
                        let outer = pass.scissor();
                        if let Some([ox, oy, ow, oh]) = outer {
                            (x0, y0, x1, y1) = (x0.max(ox), y0.max(oy), x1.min(ox + ow), y1.min(oy + oh));
                        }
                        if x1 > x0 && y1 > y0 {
                            pass.set_scissor(Some([x0, y0, x1 - x0, y1 - y0]), size);
                            self.draw_layer_range(pass, format, l.begin + 1..l.end, target, hook);
                            pass.set_scissor(outer, size);
                        }
                    }
                } else {
                    self.draw_layer_range(pass, format, l.begin + 1..l.end, target, hook);
                }
            }
            cursor = l.end + 1;
        }
        let include_end = range.end == self.count || self.layers.plan.iter().any(|l| l.end == range.end);
        self.draw_plain(pass, format, cursor..range.end, target, include_end, hook);
    }

    /// Ensures lazy fixed-function composite pipelines exist for every non-`Normal` [`BlendMode`]
    /// used by visible standard layers this frame, across all active target formats.
    pub fn ensure_blend_mode_pipelines(&mut self, device: &wgpu::Device) {
        const _: () = assert!(BlendMode::COUNT <= 16);
        let mut mode_bits = 0u16;
        for l in &self.layers.plan {
            if l.planned == Planned::Hidden || l.blend_mode.is_normal() {
                continue;
            }
            if l.mask.is_some() || l.motion_blur.is_some() || matches!(l.turn, Some(LayerTransform::Affine(_) | LayerTransform::Perspective(_))) {
                continue;
            }
            mode_bits |= 1u16 << l.blend_mode.as_u8();
        }
        if mode_bits == 0 {
            return;
        }
        let mut formats: Vec<wgpu::TextureFormat> =
            Vec::with_capacity(2 + self.layers.explicit_formats.len() + self.extra.len());
        for fmt in [self.format, self.layer_format()]
            .into_iter()
            .chain(self.layers.explicit_formats.iter().copied())
            .chain(self.extra.iter().map(|&(f, _)| f))
        {
            if !formats.contains(&fmt) {
                formats.push(fmt);
            }
        }
        for mode in BlendMode::ALL {
            if (mode_bits & (1u16 << mode.as_u8())) == 0 {
                continue;
            }
            for &fmt in &formats {
                self.ensure_blend_mode_pipeline(device, fmt, mode);
            }
        }
    }

    /// Ensures any already-compiled [`BlendMode`] composite pipelines also exist for `format`.
    pub fn ensure_blend_modes_for_format(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        let mut mode_bits = 0u16;
        for &(_, mode, _) in &self.layers.blend_pipelines {
            mode_bits |= 1u16 << mode.as_u8();
        }
        if mode_bits == 0 {
            return;
        }
        for mode in BlendMode::ALL {
            if (mode_bits & (1u16 << mode.as_u8())) != 0 {
                self.ensure_blend_mode_pipeline(device, format, mode);
            }
        }
    }

    fn ensure_blend_mode_pipeline(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat, mode: BlendMode) {
        if self.layers.blend_pipelines.iter().any(|(f, m, _)| *f == format && *m == mode) {
            return;
        }
        let blend = blend_mode_state(mode);
        let layout = &self.layout;
        let make = |s: &dxbc::Shaders| Self::pipeline_with(device, layout, s, format, "vs", "layer blend", blend);
        let pipeline = if let Some(s) = self.shader.as_ref() {
            make(s)
        } else {
            let device_cache = (format != wgpu::TextureFormat::Rgba8Snorm)
                .then(|| super::super::pipelines::cache::for_device(device))
                .flatten();
            if let Some(s) = device_cache.as_ref().and_then(|c| c.get_uber(self.uber_key)).and_then(|u| u.shader) {
                let p = make(&s);
                self.shader = Some(s);
                p
            } else {
                let (rebuilt, p) = Self::compile_uber_for_key(device, self.uber_key, make);
                if let Some(c) = &device_cache {
                    c.set_uber_shader(self.uber_key, rebuilt.clone());
                }
                self.shader = Some(rebuilt);
                p
            }
        };
        self.layers.blend_pipelines.push((format, mode, pipeline));
    }

    pub fn validate_layer_range(&self, range: &Range<u32>) {
        for l in &self.layers.plan {
            assert!(!(l.begin < range.start && range.start <= l.end)
                && !(l.begin < range.end && range.end <= l.end), "draw_range must not split a layer scope");
        }
    }

    fn draw_plain(&self, pass: &mut ActivePass<'_, '_>, format: wgpu::TextureFormat, range: Range<u32>, target: Option<usize>, include_end: bool, hook: &mut EffectBackdropHook<'_>) {
        let mut cursor = range.start;
        if let Some(s) = &self.surfaces {
            for index in 0..s.len() {
                let before = s.before_instance(index);
                if before < range.start || before > range.end || (before == range.end && !include_end) { continue; }
                self.draw_with_effects(pass, format, cursor..before, target, hook);
                // Only the window's own pass can punch a video's place out for its layer.
                match target {
                    None => s.draw_main(pass, index, format, self.layer_blend(target)),
                    Some(_) => s.draw_isolated(pass, index, format, self.layer_blend(target)),
                }
                cursor = before;
            }
        }
        self.draw_with_effects(pass, format, cursor..range.end, target, hook);
    }
}
