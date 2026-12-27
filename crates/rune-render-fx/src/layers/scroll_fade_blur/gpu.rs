//! GPU target lifecycle, progressive strip encoding, and composite drawing for
//! `ScrollFade::blur`.

use std::num::NonZeroU64;
use std::sync::atomic::{AtomicBool, Ordering};

use super::super::descriptor::{
    DescriptorCommit, DescriptorCtx, DescriptorSlot, QUAD_BYTES, SCROLL_FADE_BLUR_UNIFORM_BYTES,
};
use super::super::plan::{Disposition, Planned};
use super::super::{LayersFxSlotExt as _, Target, filter, slab};
pub use super::encode::{for_each_non_exempt_span, is_range_exempt};
use super::encode::trim_child_composites;
use super::{
    ChildCompositeSpec, QuadSlotPool, STRIP_UNIFORM_SLOTS, ScrollFadeBlurPipelines,
    ScrollFadeBlurUniforms, ScrollFadeExemptRange, StripGeometry, StripLayout, StripRenderSig,
    compute_strip_render_sig, pack_strip_uniforms, quad_slot_offset, rect_overlaps,
    release_owned_buffer, release_owned_texture, strip_bucket,
    strip_bucket_fits, strip_composite_quad, strip_sync_busy, strip_sync_confirmed,
    strip_uniform_stride,
    write_pod_at,
};
pub use super::{ChildComposite, ChildCompositeKey, scissor_for_rect};
#[cfg(not(target_arch = "wasm32"))]
use crate::effect_warm::hooks::EffectWarmHooks2FxExt as _;
use crate::layers::LayersPrivFxExt as _;
use crate::layers::fx_ext::LayersBindingsRebindFxExt as _;
use crate::{BlendMode, Instance};

/// GPU textures, packed uniform buffer, bind groups, and shared quad-slab slot for one strip.
pub struct StripTarget {
    pub src: Target,
    pub tmp: rune_staging::OwnedTexture,
    pub tmp_view: rune_gpu::TextureView,
    /// Single `2 * uniform_stride` buffer holding Pass 1 at `0` and Pass 2 at `uniform_stride`.
    uniforms: rune_staging::OwnedBuffer,
    uniform_stride: u64,
    pub pass1_bind: rune_gpu::BindGroup,
    pub pass2_bind: rune_gpu::BindGroup,
    pub composite: rune_gpu::BindGroup,
    composite_parent: Option<(u64, u32)>,
    pub composite_binding: u64,
    composite_slab_gen: u64,
    /// Slot index inside `ScrollFadeBlurState`'s shared composite quad vertex slab.
    pub quad_slot: usize,
    pass1_cache: DescriptorSlot<SCROLL_FADE_BLUR_UNIFORM_BYTES>,
    pass2_cache: DescriptorSlot<SCROLL_FADE_BLUR_UNIFORM_BYTES>,
    quad_cache: DescriptorSlot<QUAD_BYTES>,
    pub geom: StripGeometry,
    /// Cached composite bind groups for direct isolated child layers overlapping this strip.
    pub child_composites: Vec<ChildComposite>,
    pub(in crate::layers) rendered_sig: Option<StripRenderSig>,
    pub skip_render: bool,
    pub(super) borrowed_read: AtomicBool,
}

impl StripTarget {
    fn invalidate_render_reuse(&mut self) {
        self.rendered_sig = None;
        self.skip_render = false;
        self.src.encode_sync.invalidate();
    }

    fn forget_descriptors(&mut self) {
        self.pass1_cache.invalidate();
        self.pass2_cache.invalidate();
        self.quad_cache.invalidate();
    }

    #[inline]
    pub fn sync_confirmed(&self, ctx: DescriptorCtx, unsubmitted_flush: bool) -> bool {
        strip_sync_confirmed(
            &self.src.encode_sync,
            self.src.encoded_lost_gen,
            self.src.encoded_error_gen,
            ctx,
            unsubmitted_flush,
        )
    }

    #[inline]
    pub fn render_confirmed(&self, ctx: DescriptorCtx, slabs: &slab::LayerSlabs, unsubmitted_flush: bool) -> bool {
        self.sync_confirmed(ctx, unsubmitted_flush)
            && slabs.projection_is_confirmed(self.src.slab_slot.index(), ctx)
            && self.pass1_cache.is_confirmed_for(ctx)
    }

    #[inline]
    pub fn descriptors_confirmed(&self, ctx: DescriptorCtx) -> bool {
        self.pass1_cache.is_confirmed_for(ctx)
            && self.pass2_cache.is_confirmed_for(ctx)
            && self.quad_cache.is_confirmed_for(ctx)
    }

    fn src_bytes(&self) -> u64 {
        crate::residency::texture_logical_bytes(&self.src.texture)
    }

    fn write_uniforms(
        &mut self,
        commit: &mut DescriptorCommit,
        staging: &rune_staging::Staging,
        pass1: Option<&ScrollFadeBlurUniforms>,
        pass2: &ScrollFadeBlurUniforms,
        ctx: DescriptorCtx,
    ) {
        let write_p1 = pass1.is_some_and(|p1| {
            let w = self.pass1_cache.needs_upload(bytemuck::bytes_of(p1), ctx, commit);
            commit.note(w);
            w
        });
        let p2_bytes = bytemuck::bytes_of(pass2);
        let write_p2 = self.pass2_cache.needs_upload(p2_bytes, ctx, commit);
        commit.note(write_p2);
        if let Some(p1) = pass1
            && write_p1
            && write_p2
            && self.uniform_stride == u64::from(crate::layer_blur::MIN_UNIFORM_ALIGN)
        {
            let packed = pack_strip_uniforms(p1, pass2);
            staging.write_buffer(&self.uniforms, 0, &packed);
            return;
        }
        if let Some(p1) = pass1
            && write_p1
        {
            staging.write_buffer(&self.uniforms, 0, bytemuck::bytes_of(p1));
        }
        if write_p2 {
            staging.write_buffer(
                &self.uniforms,
                crate::layer_blur::uniform_slot_offset(1, self.uniform_stride),
                p2_bytes,
            );
        }
    }

    fn tmp_bytes(&self) -> u64 {
        crate::residency::texture_logical_bytes(&self.tmp)
            .saturating_add(self.uniforms.size())
    }

    fn total_bytes(&self) -> u64 {
        self.src_bytes().saturating_add(self.tmp_bytes())
    }

    fn drop_maybe_borrowed(self) {
        let skip = self.borrowed_read.load(Ordering::Acquire);
        release_owned_texture(self.src.texture, skip);
        if let Some((globals, _)) = self.src.composite_globals { release_owned_buffer(globals, skip); }
        release_owned_texture(self.tmp, skip);
        release_owned_buffer(self.uniforms, skip);
    }
}

/// Active scroll-fade-blur state for one `Kind::Layer` scope this frame.
pub struct ActiveScrollFadeBlur {
    pub layer_index: usize,
    pub layout: StripLayout,
    pub strips: [Option<StripTarget>; 4],
    pub exempt_ranges: Vec<ScrollFadeExemptRange>,
}

/// Per-renderer scroll-fade-blur pipelines, active strip targets, and shared quad vertex slab.
#[derive(Default)]
pub struct ScrollFadeBlurState {
    pub pipelines: Option<ScrollFadeBlurPipelines>,
    pub active: Vec<ActiveScrollFadeBlur>,
    pub(super) quad_slab: Option<rune_staging::OwnedBuffer>,
    quad_slab_cap: usize,
    quad_slots: QuadSlotPool,
    pub(super) borrowed_read_pending: AtomicBool,
    #[cfg(any(test, feature = "test-hooks"))]
    pub child_bind_creates: u64,
}

impl ScrollFadeBlurState {
    #[inline]
    pub fn has_targets(&self) -> bool {
        self.active.iter().any(|a| a.strips.iter().any(Option::is_some))
    }

    /// Vertex-buffer slice for `slot` inside the shared composite quad slab.
    #[inline]
    pub(super) fn quad_slice(&self, slot: usize) -> Option<rune_gpu::BufferSlice<'_>> {
        let slab = self.quad_slab.as_ref()?;
        let start = quad_slot_offset(slot);
        let end = start.checked_add(QUAD_BYTES as u64)?;
        if end > slab.size() {
            return None;
        }
        Some(slab.slice(start..end))
    }

    fn ensure_quad_slab(&mut self, device: &rune_gpu::Device, force_recreate: bool, borrowed: bool) -> Option<bool> {
        let need_cap = self.quad_slots.capacity();
        if need_cap == 0 || (!force_recreate && self.quad_slab.is_some() && need_cap <= self.quad_slab_cap) {
            return Some(false);
        }
        let byte_len = (need_cap as u64).checked_mul(QUAD_BYTES as u64)?;
        if let Some(old) = self.quad_slab.take() { release_owned_buffer(old, borrowed); }
        self.quad_slab = Some(rune_staging::OwnedBuffer::from(device.create_buffer(
            &rune_gpu::BufferDescriptor {
                label: Some("scroll fade blur quad slab"), size: byte_len,
                usage: rune_gpu::BufferUsages::VERTEX | rune_gpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            },
        )));
        self.quad_slab_cap = need_cap;
        self.quad_slots.on_buffer_replaced();
        Some(true)
    }

    /// Drops all active strip targets and the shared quad slab while keeping pipelines warm.
    pub fn release_targets(&mut self) { self.release_targets_with(false); }

    fn release_targets_with(&mut self, extra_borrowed: bool) {
        let borrowed = self.borrowed_read_pending.swap(false, Ordering::AcqRel) | extra_borrowed;
        for st in self.active.drain(..).flat_map(|a| a.strips.into_iter().flatten()) { st.drop_maybe_borrowed(); }
        if let Some(old) = self.quad_slab.take() { release_owned_buffer(old, borrowed); }
        self.quad_slab_cap = 0;
        self.quad_slots.reset();
    }

    /// Drops compiled pipelines, active strip targets, and the shared quad slab.
    pub fn clear_all(&mut self) {
        self.release_targets();
        self.pipelines = None;
    }

    pub fn invalidate_render_reuse(&mut self) {
        for a in &mut self.active {
            for st in a.strips.iter_mut().flatten() {
                st.invalidate_render_reuse();
            }
        }
    }

    pub fn forget_descriptors(&mut self) {
        for a in &mut self.active {
            for st in a.strips.iter_mut().flatten() {
                st.forget_descriptors();
            }
        }
    }

    pub fn invalidate_image_reuse(&mut self) {
        for a in &mut self.active {
            for st in a.strips.iter_mut().flatten() {
                if st.rendered_sig.is_some_and(|s| s.image_gen != 0) {
                    st.invalidate_render_reuse();
                }
            }
        }
    }

    pub fn all_targets_mut(&mut self) -> impl Iterator<Item = &mut Target> {
        self.active.iter_mut().flat_map(|a| a.strips.iter_mut().flatten().map(|st| &mut st.src))
    }

    pub fn get(&self, layer_index: usize) -> Option<&ActiveScrollFadeBlur> {
        self.active.iter().find(|a| a.layer_index == layer_index)
    }

    pub fn collect_residency(
        &self,
        layers_out: &mut crate::residency::OwnerResidency,
        blur_out: &mut crate::residency::OwnerResidency,
    ) -> u64 {
        let mut count = 0u64;
        for a in &self.active {
            for st in a.strips.iter().flatten() {
                count += 1;
                let sb = st.src_bytes();
                let tb = st.tmp_bytes();
                layers_out.add_pinned(sb, sb, 1);
                blur_out.add_pinned(tb, tb, 2);
            }
        }
        if let Some(slab) = &self.quad_slab {
            let alloc = slab.size();
            let used = count.saturating_mul(QUAD_BYTES as u64).min(alloc);
            blur_out.add_pinned(alloc, used, 1);
        }
        count
    }

    pub fn add_layer_stats(&self, stats: &mut crate::LayerStats) {
        for a in &self.active {
            for st in a.strips.iter().flatten() {
                stats.targets += 1;
                stats.bytes += st.total_bytes();
                if !st.skip_render {
                    // Pass 0 (source capture into `src`) + Pass 1 (fade-axis blur into `tmp`).
                    stats.extra_passes += 2;
                }
            }
        }
        if let Some(slab) = &self.quad_slab {
            stats.bytes = stats.bytes.saturating_add(slab.size());
        }
    }
}

impl Drop for ScrollFadeBlurState {
    fn drop(&mut self) { self.release_targets(); }
}

impl LayersScrollFadeBlurGpuFxExt for crate::Renderer {
    /// Ensures Pass 1 and Pass 2 pipelines exist for active scroll-fade-blur layers.
    fn ensure_scroll_fade_blur_pipelines(
        &mut self,
        device: &rune_gpu::Device,
        plus_lighter: bool,
    ) {
        const _: () = assert!(BlendMode::COUNT <= 32);
        let mut mode_bits = 0u32;
        let Some(fx) = self.layers.fx.layers_ref() else {
            return;
        };
        for l in &fx.plan {
            if l.planned != Planned::Hidden && l.scroll_fade_blur.is_some() {
                mode_bits |= 1u32 << l.blend_mode.as_u8();
            }
        }
        if mode_bits == 0 {
            return;
        }
        mode_bits |= 1u32 << BlendMode::Normal.as_u8();
        if plus_lighter {
            mode_bits |= 1u32 << BlendMode::PlusLighter.as_u8();
        }
        let layer_fmt = self.layer_format();
        let main_fmt = self.format;
        let need_warmed = fx.scroll_fade_blur.pipelines.is_none();
        #[cfg(not(target_arch = "wasm32"))]
        let warmed = if need_warmed {
            self.harvest_warmed_scroll_fade_blur()
        } else {
            None
        };
        #[cfg(target_arch = "wasm32")]
        let warmed: Option<ScrollFadeBlurPipelines> = { let _ = need_warmed; None };
        let cache = self
            .layers
            .fx
            .layers_or_init()
            .scroll_fade_blur
            .pipelines
            .get_or_insert_with(|| {
                warmed.unwrap_or_else(|| ScrollFadeBlurPipelines::new(device, &self.bind_layout, self.uber_key))
            });
        cache.ensure_pass1(device, layer_fmt);
        for mode in BlendMode::ALL {
            if (mode_bits & (1u32 << mode.as_u8())) == 0 {
                continue;
            }
            cache.ensure_pass2(device, main_fmt, mode);
            cache.ensure_pass2(device, layer_fmt, mode);
            for fmt in self.layers.explicit_formats.iter().copied().chain(self.extra.iter().map(|&(f, _)| f)) {
                cache.ensure_pass2(device, fmt, mode);
            }
        }
    }

    /// Materializes strip targets for every `Disposition::ScrollFadeBlur` layer, reuses fitting
    /// strips from the previous frame, and immediately drops any unused strips (e.g. when an edge
    /// returns to strength `0`).
    fn prepare_scroll_fade_blurs(
        &mut self,
        device: &rune_gpu::Device,
        staging: &rune_staging::Staging,
        instances: &[Instance],
    ) {
        self.layers.encode_tracker.prune_finished();
        let Some(fx) = self.layers.fx.layers_mut() else {
            return;
        };
        fx.scroll_fade_blur.quad_slots.reclaim();
        let mut old_strips: Vec<StripTarget> = std::mem::take(&mut fx.scroll_fade_blur.active)
            .into_iter()
            .flat_map(|a| a.strips.into_iter().flatten())
            .collect();
        if self.layers.pending_scroll_fade_blurs.is_empty() || fx.scroll_fade_blur.pipelines.is_none() {
            for st in old_strips { st.drop_maybe_borrowed(); }
            fx.scroll_fade_blur.release_targets();
            return;
        }
        let borrowed_pending = fx.scroll_fade_blur.borrowed_read_pending.swap(false, Ordering::AcqRel);
        let layer_fmt = self.layer_format();
        let max_dim = self.max_texture_dim;
        let viewport_valid = self.layers.viewport.0 > 0 && self.layers.viewport.1 > 0 && max_dim > 0;
        let unsubmitted_flush = self.uploads.unsubmitted_flush.load(Ordering::Acquire);
        // Match `drop_shadow`: keep strips/slab untouched while another tracked encoder is open.
        let in_flight = unsubmitted_flush || self.uploads.outstanding_encoders.load(Ordering::Acquire) > 0;
        let ctx = self.descriptor_ctx(staging);
        let mut next_active = Vec::new();
        #[cfg(any(test, feature = "test-hooks"))]
        let mut child_bind_creates = 0u64;
        let plan_len = self.layers.fx.layers_ref().unwrap().plan.len();
        for index in 0..plan_len {
            let l = {
                let fx = self.layers.fx.layers_mut().unwrap();
                if !matches!(fx.planner.dispositions.get(index), Some(Disposition::ScrollFadeBlur { .. })) {
                    continue;
                }
                if !viewport_valid {
                    fx.planner.dispositions[index] = Disposition::Inline;
                    continue;
                }
                fx.plan[index]
            };
            let Some(sfb_idx) = l.scroll_fade_blur else { continue };
            let Some(draw) = self.layers.pending_scroll_fade_blurs.get(sfb_idx).cloned() else { continue };
            let layout = StripLayout::from_draw(&draw);
            if layout.active_count() == 0 {
                self.layers.fx.layers_mut().unwrap().planner.dispositions[index] = Disposition::Inline;
                continue;
            }
            let mut buckets: [Option<([u32; 2], [u32; 2], [u32; 2])>; 4] = [None; 4];
            let mut dims_fit = true;
            for edge in 0..4 {
                let Some(geom) = layout.strips[edge] else { continue };
                match (strip_bucket(geom.cap_rect, max_dim), strip_bucket(geom.tmp_rect, max_dim)) {
                    (Some((cb, ce)), Some((tb, _))) => buckets[edge] = Some((cb, ce, tb)),
                    _ => { dims_fit = false; break; }
                }
            }
            if !dims_fit {
                self.layers.fx.layers_mut().unwrap().planner.dispositions[index] = Disposition::Inline;
                continue;
            }
            let mut strips: [Option<StripTarget>; 4] = [None, None, None, None];
            let mut all_fit = true;
            for edge in 0..4 {
                let Some(geom) = layout.strips[edge] else { continue };
                let Some((cap_bucket, cap_ext, tmp_bucket)) = buckets[edge] else { continue };
                let p1 = geom.pass1_uniforms(draw.clip_rect);
                let sig = compute_strip_render_sig(self, index, &geom, p1.valid_bounds, &draw.exempt_ranges, instances);
                let fits = |st: &StripTarget| {
                    !in_flight
                        && !strip_sync_busy(&st.src.encode_sync)
                        && !st.borrowed_read.load(Ordering::Acquire)
                        && strip_bucket_fits(&st.src.texture, cap_bucket, layer_fmt)
                        && strip_bucket_fits(&st.tmp, tmp_bucket, layer_fmt)
                };
                let reused = sig
                    .and_then(|s| old_strips.iter().position(|st| fits(st) && st.rendered_sig == Some(s) && st.src.encode_sync.is_confirmed()))
                    .or_else(|| old_strips.iter().position(|st| fits(st) && st.geom.edge == edge))
                    .or_else(|| old_strips.iter().position(fits));
                let mut st = match reused {
                    Some(pos) => {
                        let mut st = old_strips.swap_remove(pos);
                        st.geom = geom;
                        if st.src.binding != self.layers.bindings {
                            st.forget_descriptors();
                        }
                        self.rebind_if_stale(device, &mut st.src);
                        st
                    }
                    None => match self.make_strip_target(device, cap_bucket, tmp_bucket, geom) {
                        Some(st) => st,
                        None => { all_fit = false; break; }
                    },
                };
                let fx = self.layers.fx.layers_mut().unwrap();
                let pass1 = if let Some(sig) = sig
                    && st.rendered_sig == Some(sig)
                    && st.render_confirmed(ctx, &fx.slabs, unsubmitted_flush)
                {
                    st.skip_render = true;
                    None
                } else {
                    st.skip_render = false;
                    st.rendered_sig = sig;
                    st.src.encoded_lost_gen = ctx.lost_gen;
                    st.src.encoded_error_gen = ctx.error_gen;
                    st.src.encode_sync.invalidate();
                    let proj = [geom.cap_rect[0], geom.cap_rect[1], cap_ext[0] as f32, cap_ext[1] as f32];
                    fx.slabs.write_projection_cached(st.src.slab_slot.index(), proj, ctx, &mut self.layers.descriptor_commit);
                    Some(&p1)
                };
                let p2 = geom.pass2_uniforms(draw.clip_rect);
                st.write_uniforms(&mut self.layers.descriptor_commit, staging, pass1, &p2, ctx);

                // Reuse cached projection-rebound composites for direct materialized child layers
                // overlapping this strip's capture rect, evicting unused or stale entries in place.
                for entry in &mut st.child_composites { entry.used = false; }
                let bindings = self.layers.bindings;
                let slab_gen = fx.slabs.generation();
                let src_slot = st.src.slab_slot.index();
                let src_proj = fx.slabs.projection_binding(src_slot);
                for child_idx in (index + 1)..fx.plan.len() {
                    let c = fx.plan[child_idx];
                    if c.begin >= l.end {
                        break;
                    }
                    let disp = fx.planner.dispositions[child_idx];
                    if !matches!(disp, Disposition::Render { .. } | Disposition::Cached { .. }) {
                        continue;
                    }
                    // Only bind direct materialized children (no materialized layer between `index` and `child_idx`).
                    let mut p = c.parent;
                    let mut direct = false;
                    while let Some(pi) = p {
                        if pi == index {
                            direct = true;
                            break;
                        }
                        if matches!(
                            fx.planner.dispositions[pi],
                            Disposition::Render { .. } | Disposition::Cached { .. } | Disposition::ScrollFadeBlur { .. }
                        ) {
                            break;
                        }
                        p = fx.plan[pi].parent;
                    }
                    if !direct {
                        continue;
                    }
                    let r = disp.rect();
                    let (rx, ry) = (c.motion_blur_reach[0].max(0.0), c.motion_blur_reach[1].max(0.0));
                    let [dsl, dst, dsr, dsb] = c.drop_shadow_reach.map(|v| v.max(0.0));
                    let child_bounds = [
                        r[0] - rx - dsl,
                        r[1] - ry - dst,
                        r[0] + r[2] + rx + dsr,
                        r[1] + r[3] + ry + dsb,
                    ];
                    if !rect_overlaps(child_bounds, geom.cap_rect) {
                        continue;
                    }
                    if let Some(tc) = fx.targets[child_idx].as_ref() {
                        let spec = ChildCompositeSpec::for_target(
                            tc, c.fade_stops, &self.globals, bindings, slab_gen, src_slot, src_proj,
                            &self.image_sampler, fx.mip_sampler.as_ref(), &self.bind_layout,
                        );
                        if let Some(entry) = st.child_composites.iter_mut().find(|e| !e.used && e.key.matches(&spec)) {
                            entry.child_idx = child_idx;
                            entry.used = true;
                        } else {
                            let (bind_group, bind_group_mip0) = filter::composite_bind_groups(
                                device, &self.bind_layout, spec.globals, &self.spatial_buf, self.uber.outlines(),
                                &self.atlas, &tc.texture, &self.image_sampler, fx.mip_sampler.as_ref(), src_proj,
                            );
                            #[cfg(any(test, feature = "test-hooks"))]
                            { child_bind_creates += 1; }
                            st.child_composites.push(ChildComposite {
                                child_idx, key: ChildCompositeKey::from_spec(&spec), bind_group, bind_group_mip0, used: true,
                            });
                        }
                    }
                }
                st.child_composites.retain(|e| e.used);
                trim_child_composites(&mut st.child_composites);
                strips[edge] = Some(st);
            }
            if !all_fit {
                old_strips.extend(strips.into_iter().flatten());
                self.layers.fx.layers_mut().unwrap().planner.dispositions[index] = Disposition::Inline;
                continue;
            }
            next_active.push(ActiveScrollFadeBlur {
                layer_index: index,
                layout,
                strips,
                exempt_ranges: draw.exempt_ranges,
            });
        }
        let fx = self.layers.fx.layers_mut().unwrap();
        #[cfg(any(test, feature = "test-hooks"))]
        { fx.scroll_fade_blur.child_bind_creates += child_bind_creates; }
        if next_active.is_empty() {
            for st in old_strips { st.drop_maybe_borrowed(); }
            fx.scroll_fade_blur.release_targets_with(borrowed_pending);
            return;
        }
        let Some(reallocated) = fx.scroll_fade_blur.ensure_quad_slab(device, borrowed_pending || in_flight, borrowed_pending) else {
            for st in old_strips { st.drop_maybe_borrowed(); }
            for a in next_active {
                fx.planner.dispositions[a.layer_index] = Disposition::Inline;
                for st in a.strips.into_iter().flatten() { st.drop_maybe_borrowed(); }
            }
            fx.scroll_fade_blur.release_targets_with(borrowed_pending);
            return;
        };
        for st in old_strips {
            fx.scroll_fade_blur.quad_slots.release(st.quad_slot, &st.src.encode_sync, reallocated);
            st.drop_maybe_borrowed();
        }
        fx.scroll_fade_blur.active = next_active;
        if let Some(quad_buf) = fx.scroll_fade_blur.quad_slab.as_ref() {
            for a in &mut fx.scroll_fade_blur.active {
                let layer = fx.plan[a.layer_index];
                for st in a.strips.iter_mut().flatten() {
                    if reallocated {
                        st.quad_cache = DescriptorSlot::new();
                    }
                    let mut quad = strip_composite_quad(st.geom.vis_rect, &layer);
                    if !crate::layers_core::policy::is_sdr_8bit(st.src.texture.format()) {
                        quad = quad.with_layer_dither(layer.dither);
                    }
                    write_pod_at(
                        &mut self.layers.descriptor_commit,
                        &mut st.quad_cache,
                        staging,
                        quad_buf,
                        quad_slot_offset(st.quad_slot),
                        &quad,
                        ctx,
                    );
                }
            }
        }
    }

    /// Rebinds each active strip's composite bind group to its nearest materialized parent layer.
    fn rebind_scroll_fade_blur_composites(&mut self, device: &rune_gpu::Device) {
        let Some((slab_gen, active_len)) = self
            .layers
            .fx
            .layers_ref()
            .filter(|fx| !fx.scroll_fade_blur.active.is_empty())
            .map(|fx| (fx.slabs.generation(), fx.scroll_fade_blur.active.len()))
        else {
            return;
        };
        let bindings = self.layers.bindings;
        #[cfg(any(test, feature = "test-hooks"))]
        let mut child_bind_creates = 0u64;
        for i in 0..active_len {
            let parent = {
                let fx = self.layers.fx.layers_ref().unwrap();
                let layer_index = fx.scroll_fade_blur.active[i].layer_index;
                fx.plan[layer_index].parent
            };
            let parent_info = self.layer_target(parent).and_then(|p| {
                self.layers.fx.layers_ref().unwrap().targets[p]
                    .as_ref()
                    .map(|t| (t.identity, t.slab_slot.index()))
            });
            let outlines = self.uber.outlines();
            let (layout, main_globals, spatial, atlas, sampler) = (&self.bind_layout, &*self.globals, &*self.spatial_buf, &self.atlas, &self.image_sampler);
            let layers = self.layers.fx.layers_mut().unwrap();
            let (plan, slabs, targets, mip_sampler) = (&layers.plan, &layers.slabs, &layers.targets, layers.mip_sampler.as_ref());
            let parent_proj = parent_info.and_then(|(_, slot)| slabs.projection_binding(slot));
            for st in layers.scroll_fade_blur.active[i].strips.iter_mut().flatten() {
                if st.composite_parent != parent_info
                    || st.composite_binding != bindings
                    || (parent_info.is_some() && st.composite_slab_gen != slab_gen)
                {
                    st.composite = slab::bind_group(device, layout, main_globals, spatial, outlines, atlas, &st.tmp, sampler, parent_proj);
                    st.composite_parent = parent_info;
                    st.composite_binding = bindings;
                    st.composite_slab_gen = slab_gen;
                }
                let src_slot = st.src.slab_slot.index();
                let src_proj = slabs.projection_binding(src_slot);
                st.child_composites.retain_mut(|entry| {
                    let Some(tc) = targets.get(entry.child_idx).and_then(Option::as_ref) else { return false };
                    let fade_stops = plan.get(entry.child_idx).and_then(|l| l.fade_stops);
                    let spec = ChildCompositeSpec::for_target(
                        tc, fade_stops, main_globals, bindings, slab_gen, src_slot, src_proj, sampler, mip_sampler, layout,
                    );
                    if !entry.key.matches(&spec) {
                        (entry.bind_group, entry.bind_group_mip0) = filter::composite_bind_groups(device, layout, spec.globals, spatial, outlines, atlas, &tc.texture, sampler, mip_sampler, src_proj);
                        entry.key = ChildCompositeKey::from_spec(&spec);
                        #[cfg(any(test, feature = "test-hooks"))]
                        { child_bind_creates += 1; }
                    }
                    true
                });
                trim_child_composites(&mut st.child_composites);
            }
        }
        #[cfg(any(test, feature = "test-hooks"))]
        { self.layers.fx.layers_mut().unwrap().scroll_fade_blur.child_bind_creates += child_bind_creates; }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait LayersScrollFadeBlurGpuFxExt {
    fn ensure_scroll_fade_blur_pipelines(&mut self, p0: &rune_gpu::Device, p1: bool);
    fn prepare_scroll_fade_blurs(&mut self, p0: &rune_gpu::Device, p1: &rune_staging::Staging, p2: &[Instance]);
    fn rebind_scroll_fade_blur_composites(&mut self, p0: &rune_gpu::Device);
}

impl LayersScrollFadeBlurGpuPrivFxExt for crate::Renderer {

    fn make_strip_target(
        &mut self,
        device: &rune_gpu::Device,
        cap_bucket: [u32; 2],
        tmp_bucket: [u32; 2],
        geom: StripGeometry,
    ) -> Option<StripTarget> {
        let max_dim = self.max_texture_dim;
        if cap_bucket[0] == 0 || cap_bucket[1] == 0 || tmp_bucket[0] == 0 || tmp_bucket[1] == 0
            || cap_bucket[0] > max_dim || cap_bucket[1] > max_dim
            || tmp_bucket[0] > max_dim || tmp_bucket[1] > max_dim
        {
            return None;
        }
        let src = self.make_target(device, cap_bucket);
        let fmt = self.layer_format();
        let tmp = rune_staging::OwnedTexture::from(device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("scroll fade blur strip"),
            size: rune_gpu::Extent3d { width: tmp_bucket[0], height: tmp_bucket[1], depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: fmt,
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        }));
        let tmp_view = tmp.create_view(&Default::default());
        let uniform_stride = strip_uniform_stride(device.limits().min_uniform_buffer_offset_alignment);
        let uniform_bytes = uniform_stride.checked_mul(STRIP_UNIFORM_SLOTS as u64)?;
        let uniforms = rune_staging::OwnedBuffer::from(device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("scroll fade blur uniforms"),
            size: uniform_bytes,
            usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        }));
        let uniform_size = NonZeroU64::new(SCROLL_FADE_BLUR_UNIFORM_BYTES as u64);
        let pipelines = self.layers.fx.layers_ref()?.scroll_fade_blur.pipelines.as_ref()?;
        let pass1_bind = device.create_bind_group(&rune_gpu::BindGroupDescriptor {
            label: Some("scroll fade blur pass1"),
            layout: &pipelines.pass1_bind_layout,
            entries: &[
                rune_gpu::BindGroupEntry { binding: 0, resource: rune_gpu::BindingResource::TextureView(&src.view) },
                rune_gpu::BindGroupEntry { binding: 1, resource: rune_gpu::BindingResource::Sampler(&self.image_sampler) },
                rune_gpu::BindGroupEntry {
                    binding: 2,
                    resource: rune_gpu::BindingResource::Buffer(rune_gpu::BufferBinding {
                        buffer: &uniforms,
                        offset: 0,
                        size: uniform_size,
                    }),
                },
            ],
        });
        let pass2_bind = device.create_bind_group(&rune_gpu::BindGroupDescriptor {
            label: Some("scroll fade blur pass2"),
            layout: &pipelines.pass2_uniform_layout,
            entries: &[rune_gpu::BindGroupEntry {
                binding: 0,
                resource: rune_gpu::BindingResource::Buffer(rune_gpu::BufferBinding {
                    buffer: &uniforms,
                    offset: crate::layer_blur::uniform_slot_offset(1, uniform_stride),
                    size: uniform_size,
                }),
            }],
        });
        let composite = Self::bind_group(
            device,
            &self.bind_layout,
            &self.globals,
            &self.spatial_buf,
            self.uber.outlines(),
            &self.atlas,
            &tmp,
            &self.image_sampler,
            None,
        );
        let quad_slot = self.layers.fx.layers_mut()?.scroll_fade_blur.quad_slots.alloc()?;
        let src_slab_gen = src.slab_gen;
        Some(StripTarget {
            src,
            tmp,
            tmp_view,
            uniforms,
            uniform_stride,
            pass1_bind,
            pass2_bind,
            composite,
            composite_parent: None,
            composite_binding: self.layers.bindings,
            composite_slab_gen: src_slab_gen,
            quad_slot,
            pass1_cache: DescriptorSlot::new(),
            pass2_cache: DescriptorSlot::new(),
            quad_cache: DescriptorSlot::new(),
            geom,
            child_composites: Vec::new(),
            rendered_sig: None,
            skip_render: false,
            borrowed_read: AtomicBool::new(false),
        })
    }

}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
trait LayersScrollFadeBlurGpuPrivFxExt {
    fn make_strip_target(&mut self, p0: &rune_gpu::Device, p1: [u32; 2], p2: [u32; 2], p3: StripGeometry) -> Option<StripTarget>;
}
