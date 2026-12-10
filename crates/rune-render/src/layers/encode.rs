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

/// Collision-free identity of a live `wgpu::CommandEncoder`, captured verbatim from the exact
/// discriminant and backend handle ID fed to `wgpu::CommandEncoder::hash` (zero lossy hashing,
/// zero heap allocation on `wgpu-core` and WebGPU backends).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EncoderKey {
    Inline { len: u8, bytes: [u8; 32] },
    Heap(Box<[u8]>),
}

struct ExactHashCapture {
    len: usize,
    inline: [u8; 32],
    heap: Vec<u8>,
}

impl ExactHashCapture {
    #[inline]
    fn new() -> Self {
        Self {
            len: 0,
            inline: [0u8; 32],
            heap: Vec::new(),
        }
    }

    #[inline]
    fn push_raw(&mut self, slice: &[u8]) {
        if self.heap.is_empty() && self.len.saturating_add(slice.len()) <= self.inline.len() {
            self.inline[self.len..self.len + slice.len()].copy_from_slice(slice);
            self.len += slice.len();
        } else {
            if self.heap.is_empty() {
                self.heap.reserve(self.len.saturating_add(slice.len()));
                self.heap.extend_from_slice(&self.inline[..self.len]);
            }
            self.heap.extend_from_slice(slice);
            self.len += slice.len();
        }
    }

    #[inline]
    fn into_key(self) -> EncoderKey {
        if self.heap.is_empty() {
            EncoderKey::Inline {
                len: self.len as u8,
                bytes: self.inline,
            }
        } else {
            EncoderKey::Heap(self.heap.into_boxed_slice())
        }
    }
}

impl Hasher for ExactHashCapture {
    #[inline]
    fn finish(&self) -> u64 {
        0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let len = (bytes.len() as u64).to_le_bytes();
        self.push_raw(&len);
        self.push_raw(bytes);
    }
}

impl EncoderKey {
    #[inline]
    pub fn from_encoder(encoder: &wgpu::CommandEncoder) -> Self {
        let mut capture = ExactHashCapture::new();
        encoder.hash(&mut capture);
        capture.into_key()
    }
}

/// Lock-free per-physical-target encode/submission synchronization shared between one `Target`
/// and every live unsubmitted `EncodeToken` whose `CommandEncoder` recorded a render pass
/// (cached or uncached) into that physical target texture.
#[derive(Default)]
pub struct TargetEncodeSync {
    /// Non-zero monotonic sequence of the latest render pass recorded into this physical target
    /// (`0` = never encoded or invalidated).
    latest_seq: AtomicU64,
    /// Sequence confirmed as the most recent submitted write to this physical target
    /// (`0` = unconfirmed or invalidated).
    confirmed_seq: AtomicU64,
    /// Live unsubmitted encoders that recorded a render pass into this physical target and
    /// have neither passed through `before_submit` nor dropped/completed.
    unsubmitted: AtomicU32,
}

impl TargetEncodeSync {
    #[inline]
    pub fn is_confirmed(&self) -> bool {
        if self.unsubmitted.load(Ordering::Acquire) != 0 {
            return false;
        }
        let latest = self.latest_seq.load(Ordering::Acquire);
        latest != 0 && self.confirmed_seq.load(Ordering::Acquire) == latest
    }

    #[inline]
    pub fn invalidate(&self) {
        self.confirmed_seq.store(0, Ordering::Release);
        self.latest_seq.store(0, Ordering::Release);
    }

    #[inline]
    fn on_record(&self, seq: u64) {
        self.unsubmitted.fetch_add(1, Ordering::AcqRel);
        self.confirmed_seq.store(0, Ordering::Release);
        self.latest_seq.store(seq, Ordering::Release);
    }

    #[inline]
    fn on_submit(&self, seq: u64) {
        if self.latest_seq.load(Ordering::Acquire) == seq {
            self.confirmed_seq.store(seq, Ordering::Release);
        } else {
            // An older held encoder submitted out of order after a newer pass or invalidation and
            // will overwrite this physical target's GPU texture: invalidate unconditionally.
            self.confirmed_seq.store(0, Ordering::Release);
            self.latest_seq.store(0, Ordering::Release);
        }
        self.unsubmitted.fetch_sub(1, Ordering::AcqRel);
    }

    #[inline]
    fn on_drop_unsubmitted(&self, seq: u64) {
        let _cleared_confirmed =
            self.confirmed_seq
                .compare_exchange(seq, 0, Ordering::AcqRel, Ordering::Acquire);
        let _cleared_latest =
            self.latest_seq
                .compare_exchange(seq, 0, Ordering::AcqRel, Ordering::Acquire);
        self.unsubmitted.fetch_sub(1, Ordering::AcqRel);
    }

    #[inline]
    fn on_drop_after_before_submit(&self, seq: u64) {
        let _cleared_confirmed =
            self.confirmed_seq
                .compare_exchange(seq, 0, Ordering::AcqRel, Ordering::Acquire);
        let _cleared_latest =
            self.latest_seq
                .compare_exchange(seq, 0, Ordering::AcqRel, Ordering::Acquire);
    }

    #[inline]
    fn on_untracked_complete(&self) {
        self.confirmed_seq.store(0, Ordering::Release);
        self.latest_seq.store(0, Ordering::Release);
        self.unsubmitted.fetch_sub(1, Ordering::AcqRel);
    }
}

struct EncodeToken {
    encoder_key: EncoderKey,
    targets: Vec<(Arc<TargetEncodeSync>, u64)>,
    state: AtomicU8,
}

struct EncodeDropGuard {
    token: Arc<EncodeToken>,
    completed: bool,
}

impl EncodeDropGuard {
    #[inline]
    fn complete(&mut self) {
        self.completed = true;
        if self
            .token
            .state
            .compare_exchange(
                ENCODE_PENDING,
                ENCODE_COMPLETED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            for (sync, _) in &self.token.targets {
                sync.on_untracked_complete();
            }
        }
    }
}

impl Drop for EncodeDropGuard {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        match self.token.state.swap(ENCODE_DROPPED, Ordering::AcqRel) {
            ENCODE_PENDING => {
                for (sync, seq) in &self.token.targets {
                    sync.on_drop_unsubmitted(*seq);
                }
            }
            ENCODE_SUBMITTED => {
                for (sync, seq) in &self.token.targets {
                    sync.on_drop_after_before_submit(*seq);
                }
            }
            _ => {}
        }
    }
}

/// Tracks all live unsubmitted `CommandEncoder`s that recorded isolated layer passes (cached or
/// uncached) so `Renderer::before_submit` confirms each touched physical target ONLY when that
/// encoder is its newest writer, and invalidates any target overwritten out of order by a
/// late-submitted encoder.
pub struct EncodeTracker {
    has_pending: AtomicBool,
    next_seq: AtomicU64,
    pending: Mutex<Vec<Arc<EncodeToken>>>,
}

impl Default for EncodeTracker {
    fn default() -> Self {
        Self {
            has_pending: AtomicBool::new(false),
            next_seq: AtomicU64::new(1),
            pending: Mutex::new(Vec::new()),
        }
    }
}

impl EncodeTracker {
    #[inline]
    pub fn alloc_seq(&self) -> u64 {
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        if seq == 0 {
            self.next_seq.fetch_add(1, Ordering::Relaxed)
        } else {
            seq
        }
    }

    /// Registers one encoder and the `(TargetEncodeSync, seq)` pairs it wrote, attaching its
    /// completion/drop guard to `encoder.on_submitted_work_done`.
    pub fn record_encoder(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        targets: Vec<(Arc<TargetEncodeSync>, u64)>,
    ) {
        if targets.is_empty() {
            return;
        }
        let token = Arc::new(EncodeToken {
            encoder_key: EncoderKey::from_encoder(encoder),
            targets,
            state: AtomicU8::new(ENCODE_PENDING),
        });
        {
            let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            pending.retain(|t| t.state.load(Ordering::Acquire) == ENCODE_PENDING);
            pending.push(Arc::clone(&token));
            self.has_pending.store(true, Ordering::Release);
        }
        let mut guard = EncodeDropGuard {
            token,
            completed: false,
        };
        encoder.on_submitted_work_done(move || {
            guard.complete();
        });
    }

    /// Processes `encoder` at `Renderer::before_submit`: removes its pending entry (if any),
    /// confirms every touched physical target iff `encoder` is its newest writer, and invalidates
    /// any target whose texture `encoder` is overwriting out of order.
    /// Steady frames with no pending layer encodes return after one atomic load.
    pub fn confirm_submit(&self, encoder: &wgpu::CommandEncoder) {
        if !self.has_pending.load(Ordering::Acquire) {
            return;
        }
        let key = EncoderKey::from_encoder(encoder);
        let mut first_match: Option<Arc<EncodeToken>> = None;
        let mut extra_matches: Vec<Arc<EncodeToken>> = Vec::new();
        {
            let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            pending.retain(|tok| {
                if tok.state.load(Ordering::Acquire) != ENCODE_PENDING {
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
                        if first_match.is_none() {
                            first_match = Some(Arc::clone(tok));
                        } else {
                            extra_matches.push(Arc::clone(tok));
                        }
                    }
                    return false;
                }
                true
            });
            self.has_pending.store(!pending.is_empty(), Ordering::Release);
        }
        for tok in first_match.iter().chain(&extra_matches) {
            for (sync, seq) in &tok.targets {
                sync.on_submit(*seq);
            }
        }
    }

    /// Prunes already-submitted or dropped encoder tokens at `prepare` time while keeping all live
    /// unsubmitted encoders tracked so any late out-of-order submit still invalidates its targets.
    pub fn prune_finished(&mut self) {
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
        let mut recorded_targets: Vec<(Arc<TargetEncodeSync>, u64)> = Vec::new();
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
                    let seq = self.layers.encode_tracker.alloc_seq();
                    tile.target.encode_sync.on_record(seq);
                    recorded_targets.push((Arc::clone(&tile.target.encode_sync), seq));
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
            let seq = self.layers.encode_tracker.alloc_seq();
            target.encode_sync.on_record(seq);
            recorded_targets.push((Arc::clone(&target.encode_sync), seq));
        }
        if !recorded_targets.is_empty() {
            self.layers.encode_tracker.record_encoder(encoder, recorded_targets);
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
