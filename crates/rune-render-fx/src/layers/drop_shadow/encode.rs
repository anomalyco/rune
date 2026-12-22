//! Alpha-blur pass encoding and drop-shadow layer compositing.

use std::mem::size_of;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use rune_alloc::SmallBuf;

use super::gpu::{ActiveDropShadow, CompositeBindRef, DropShadowState, sync_busy};
use super::{
    DropShadowBlurUniforms, DropShadowCompositeUniforms, MAX_DROP_SHADOWS, checked_viewport,
};
use crate::layers::{LayersFxSlotExt as _, Target};
use crate::layers::encode::TargetEncodeSync;
use crate::pass::ActivePass;
use crate::BlendMode;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SlabAction { Reuse, DeferRotate, Allocate(usize, usize), FailClosed }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SlabRegion {
    pub(super) current: usize,
    pub(super) needed: usize,
    pub(super) stride: u32,
    pub(super) initial: usize,
}

#[inline]
pub(super) const fn packed_drop_shadow_strides(min_uniform_align: u32) -> (u32, u32) {
    let clamped = if min_uniform_align > (1u32 << 30) { 1u32 << 30 } else { min_uniform_align };
    (
        crate::layer_blur::packed_uniform_stride(size_of::<DropShadowBlurUniforms>() as u64, clamped) as u32,
        crate::layer_blur::packed_uniform_stride(size_of::<DropShadowCompositeUniforms>() as u64, clamped) as u32,
    )
}

#[inline]
pub(super) const fn packed_uniform_layout(
    blur_cap: usize, comp_cap: usize, blur_stride: u32, comp_stride: u32,
) -> Option<(u64, u64)> {
    let blur_bytes = match (blur_cap as u64).checked_mul(blur_stride as u64) { Some(b) => b, None => return None };
    let comp_bytes = match (comp_cap as u64).checked_mul(comp_stride as u64) { Some(b) => b, None => return None };
    match blur_bytes.checked_add(comp_bytes) { Some(total) => Some((blur_bytes, total)), None => None }
}

fn desired_region_cap(r: SlabRegion, shrink_pending: bool) -> usize {
    if r.needed > r.current {
        return r.needed.checked_next_power_of_two().unwrap_or(usize::MAX).max(r.initial);
    }
    if shrink_pending {
        return crate::backdrop_blur::plan::pending_uniform_slab_capacity(r.needed, r.current, r.initial);
    }
    crate::backdrop_blur::plan::shrink_uniform_slab_capacity(r.needed, r.current, r.initial)
}

pub(super) fn plan_combined_slab(
    blur: SlabRegion, comp: SlabRegion, max_buffer_size: u64, force_recreate: bool, rotate_pending: bool, shrink_pending: bool,
) -> SlabAction {
    if blur.needed == 0 && comp.needed == 0 {
        return if force_recreate { SlabAction::DeferRotate } else { SlabAction::Reuse };
    }
    let min_bytes = u64::from(blur.stride).saturating_add(u64::from(comp.stride));
    if blur.stride == 0 || comp.stride == 0 || max_buffer_size < min_bytes {
        return SlabAction::FailClosed;
    }
    let max_blur = (max_buffer_size.min(u32::MAX as u64) / u64::from(blur.stride)) as usize;
    let max_comp = (max_buffer_size.min(u32::MAX as u64) / u64::from(comp.stride)) as usize;
    let recreate = force_recreate || rotate_pending;
    let mut b = desired_region_cap(blur, shrink_pending).clamp(1, max_blur);
    let mut c = desired_region_cap(comp, shrink_pending).clamp(1, max_comp);
    if packed_uniform_layout(b, c, blur.stride, comp.stride).is_none_or(|(_, t)| t > max_buffer_size) {
        (b, c) = (b.min(blur.needed.max(1)), c.min(comp.needed.max(1)));
        if packed_uniform_layout(b, c, blur.stride, comp.stride).is_none_or(|(_, t)| t > max_buffer_size) {
            let b_avail = ((max_buffer_size - u64::from(comp.stride)).min(u32::MAX as u64) / u64::from(blur.stride)) as usize;
            b = b.min(b_avail).max(1);
            let b_bytes = u64::from(blur.stride).saturating_mul(b as u64);
            let c_avail = ((max_buffer_size - b_bytes).min(u32::MAX as u64) / u64::from(comp.stride)) as usize;
            c = c.min(c_avail).max(1);
        }
    }
    if !recreate && b == blur.current && c == comp.current { SlabAction::Reuse } else { SlabAction::Allocate(b, c) }
}

impl DropShadowState {
    #[inline]
    pub fn has_targets(&self) -> bool {
        !self.cache.is_empty() || !self.spare_r8.is_empty() || !self.spare_accum.is_empty()
            || self.work_r8.is_some() || self.active.iter().any(|a| a.accum.is_some())
    }

    #[inline]
    pub(crate) fn has_oversized_uniforms(&self) -> bool {
        self.pipelines.as_ref().is_some_and(super::pipelines::DropShadowPipelines::is_oversized)
    }

    pub(crate) fn shrink_uniforms_to_initial(&mut self, device: &rune_gpu::Device) {
        if self.has_unsubmitted_work() || self.borrowed_read_pending.load(Ordering::Acquire) {
            if let Some(p) = self.pipelines.as_mut() { p.mark_rotate_pending(); p.mark_shrink_pending(); }
            return;
        }
        let Some(p) = self.pipelines.as_mut() else { return };
        if !p.shrink_to_initial(device) { return; }
        let slab_gen = p.slab_gen;
        self.last_slab_gen = slab_gen;
        self.drop_stale_binds(slab_gen);
    }

    pub(crate) fn release_targets_and_shrink(&mut self, device: Option<&rune_gpu::Device>, in_flight: bool) {
        let busy = in_flight || self.has_unsubmitted_work() || self.borrowed_read_pending.load(Ordering::Acquire);
        self.release_targets();
        if busy {
            if let Some(p) = self.pipelines.as_mut() { p.mark_rotate_pending(); p.mark_shrink_pending(); }
        } else if let Some(dev) = device {
            self.shrink_uniforms_to_initial(dev);
        }
    }

    pub fn invalidate_render_reuse(&mut self) {
        for entry in &self.cache { entry.encode_sync.invalidate(); }
    }

    pub fn get(&self, layer_index: usize) -> Option<&ActiveDropShadow> {
        self.active.iter().find(|a| a.layer_index == layer_index)
    }

    pub fn collect_residency(&self, blur_out: &mut crate::residency::OwnerResidency) {
        for entry in &self.cache {
            let b = entry.bytes();
            if entry.encode_sync.is_confirmed() { blur_out.add_evictable(b, b, 1); } else { blur_out.add_pinned(b, b, 1); }
        }
        for e in self.spare_r8.iter().chain(self.spare_accum.iter()) {
            blur_out.add_evictable(e.bytes, 0, 1);
        }
        for a in &self.active {
            if let Some(acc) = &a.accum {
                let b = crate::residency::texture_logical_bytes(&acc.texture);
                blur_out.add_pinned(b, b, 1);
            }
        }
        if let Some(w) = &self.work_r8 { let b = w.bytes(); blur_out.add_evictable(b, b, 1); }
        if let Some(p) = &self.pipelines {
            let b = crate::residency::texture_logical_bytes(&p.dummy_r8);
            blur_out.add_pinned(b, b, 1);
        }
    }

    pub fn collect_gpu_resources(&self, out: &mut crate::residency::GpuResourceUsage) {
        use crate::residency::{GpuResourceKind as K, texture_logical_bytes};
        for entry in &self.cache { out.kind_mut(K::LayerBlurScratch).add(entry.bytes(), 1); }
        for e in self.spare_r8.iter().chain(self.spare_accum.iter()) {
            out.kind_mut(K::LayerBlurScratch).add(e.bytes, 1);
        }
        for a in &self.active {
            if let Some(acc) = &a.accum {
                out.kind_mut(K::LayerBlurScratch).add(texture_logical_bytes(&acc.texture), 1);
            }
        }
        if let Some(w) = &self.work_r8 { out.kind_mut(K::LayerBlurScratch).add(w.bytes(), 1); }
        if let Some(p) = &self.pipelines {
            out.kind_mut(K::LayerBlurScratch).add(texture_logical_bytes(&p.dummy_r8), 1);
            out.kind_mut(K::UniformBuffers).add(p.uniform_bytes(), 1);
        }
    }

    pub fn add_layer_stats(&self, stats: &mut crate::LayerStats) {
        for entry in &self.cache { stats.bytes += entry.bytes(); }
        if let Some(w) = &self.work_r8 { stats.bytes += w.bytes(); }
        for a in &self.active {
            if let Some(acc) = &a.accum {
                stats.bytes += crate::residency::texture_logical_bytes(&acc.texture);
                stats.extra_passes += acc.batches.len();
            }
            for job in &a.blur_jobs { stats.extra_passes += if job.direct { 2 } else { 3 }; }
        }
    }
}

impl LayersDropShadowEncodeFxExt for crate::Renderer {

    /// Composites a drop-shadow isolated layer (shadows under sharp layer) into `pass`.
    fn draw_drop_shadow_layer(
        &self,
        pass: &mut ActivePass<'_, '_>,
        format: rune_gpu::TextureFormat,
        blend: BlendMode,
        target: &Target,
        layer_index: usize,
    ) {
        let pass_tracked = pass.has_tracked_encoder();
        let drew = self.draw_drop_shadow_pass_inner(pass, format, blend, target, &target.composite, layer_index);
        // Internal borrowed passes (non-backdrop `Renderer::draw`, `draw_armed`, pose) opt into
        // `tracked_encoder = true` after `flush_uploads`. External `draw_range` passes stay
        // `false` so an unrelated outstanding internal encoder cannot mask a held external pass.
        if drew && (!pass_tracked || !self.drop_shadow_encoder_tracked(layer_index)) {
            self.mark_borrowed_drop_shadow_read(layer_index);
        }
    }

    fn draw_drop_shadow_pass(
        &self,
        pass: &mut rune_gpu::RenderPass<'_>,
        format: rune_gpu::TextureFormat,
        blend: BlendMode,
        target: &Target,
        layer_index: usize,
    ) {
        let _ = self.draw_drop_shadow_pass_inner(pass, format, blend, target, &target.composite, layer_index);
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait LayersDropShadowEncodeFxExt {
    fn draw_drop_shadow_layer(&self, p0: &mut ActivePass<'_, '_>, p1: rune_gpu::TextureFormat, p2: BlendMode, p3: &Target, p4: usize);
    fn draw_drop_shadow_pass(&self, p0: &mut rune_gpu::RenderPass<'_>, p1: rune_gpu::TextureFormat, p2: BlendMode, p3: &Target, p4: usize);
}

impl LayersDropShadowEncodeLayerFxExt for crate::Renderer {
    /// Runs any cache-missed alpha-blur passes (registering each `R8Unorm` target in
    /// `recorded_targets` so it only becomes cache-reusable once this command encoder passes
    /// through `before_submit` and is not dropped) and any >4-sigma shadow accumulation batches
    /// for drop-shadow layer `layer_index` right after its sharp subtree rendered into `target.view`.
    fn encode_drop_shadow_blurs(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        layer_index: usize,
        target: &Target,
        recorded_targets: &mut SmallBuf<(Arc<TargetEncodeSync>, u64), 8>,
    ) {
        let Some(fx) = self.layers.fx.layers_ref() else {
            return;
        };
        let Some(active) = fx.drop_shadow.get(layer_index) else {
            return;
        };
        let Some(pipes) = fx.drop_shadow.pipelines.as_ref() else {
            return;
        };
        let blur_gen = pipes.slab_gen;
        let mut written_cache = [0usize; MAX_DROP_SHADOWS];
        let mut written_len = 0usize;
        if !active.blur_jobs.is_empty()
            && let (Some(blur_pipeline), Some(work)) = (
                pipes.blur_pipeline.as_ref(),
                fx.drop_shadow.work_r8.as_ref(),
            )
            && let Some((_, work_bind)) = work.bind.as_ref().filter(|(g, _)| *g == blur_gen)
        {
            let work_size = [work.texture.width(), work.texture.height()];
            let mut wrote_work = false;
            for job in &active.blur_jobs {
                let Some(entry) = fx.drop_shadow.cache.get(job.cache_idx) else { continue };
                let Some(work_vp) = checked_viewport(job.used, work_size) else { continue };
                let entry_tex = entry.view.texture();
                let Some(entry_vp) = checked_viewport(job.used, [entry_tex.width(), entry_tex.height()]) else {
                    continue;
                };
                if job.direct {
                    let (Some(off0), Some(off1)) = (
                        pipes.blur_offset_checked(job.pass_uniforms[0]),
                        pipes.blur_offset_checked(job.pass_uniforms[1]),
                    ) else { continue };
                    // Pass 0: sharp RGBA.a -> work_r8 (horizontal)
                    Self::run_alpha_blur_pass(encoder, blur_pipeline, &work.view, &job.src_bind, off0, work_vp);
                    // Pass 1: work_r8 -> entry.view (vertical)
                    Self::run_alpha_blur_pass(encoder, blur_pipeline, &entry.view, work_bind, off1, entry_vp);
                    wrote_work = true;
                    #[cfg(any(test, feature = "test-hooks"))]
                    fx.drop_shadow.blur_passes_encoded.fetch_add(2, Ordering::Relaxed);
                } else {
                    let Some((_, out_bind)) = entry.out_bind.as_ref().filter(|(g, _)| *g == blur_gen) else {
                        continue;
                    };
                    let (Some(off0), Some(off1), Some(off2)) = (
                        pipes.blur_offset_checked(job.pass_uniforms[0]),
                        pipes.blur_offset_checked(job.pass_uniforms[1]),
                        pipes.blur_offset_checked(job.pass_uniforms[2]),
                    ) else { continue };
                    // Pass 0: sharp RGBA.a -> entry.view (exact area prefilter)
                    Self::run_alpha_blur_pass(encoder, blur_pipeline, &entry.view, &job.src_bind, off0, entry_vp);
                    // Pass 1: entry.view -> work_r8 (horizontal at reduced resolution)
                    Self::run_alpha_blur_pass(encoder, blur_pipeline, &work.view, out_bind, off1, work_vp);
                    // Pass 2: work_r8 -> entry.view (vertical at reduced resolution)
                    Self::run_alpha_blur_pass(encoder, blur_pipeline, &entry.view, work_bind, off2, entry_vp);
                    wrote_work = true;
                    #[cfg(any(test, feature = "test-hooks"))]
                    fx.drop_shadow.blur_passes_encoded.fetch_add(3, Ordering::Relaxed);
                }
                let seq = self.layers.encode_tracker.alloc_seq();
                entry.encode_sync.on_record(seq);
                recorded_targets.push((Arc::clone(&entry.encode_sync), seq));
                if written_len < written_cache.len() {
                    written_cache[written_len] = job.cache_idx;
                    written_len += 1;
                }
            }
            if wrote_work {
                let seq = self.layers.encode_tracker.alloc_seq();
                work.encode_sync.on_record(seq);
                recorded_targets.push((Arc::clone(&work.encode_sync), seq));
            }
        }
        let mut wrote_accum = false;
        if let Some(accum) = &active.accum
            && let Some(acc_vp) = checked_viewport(accum.used, [accum.texture.width(), accum.texture.height()])
            && let (Some(comp_pipeline), Some(quad)) = (
                pipes.get_composite(self.layer_format(), BlendMode::Normal),
                fx.slabs.quad_slice(target.slab_slot.index()),
            )
        {
            for batch in &accum.batches {
                let Some(comp_off) = pipes.comp_offset_checked(batch.comp_uniform_idx) else { continue };
                let load = if !wrote_accum {
                    rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT)
                } else {
                    rune_gpu::LoadOp::Load
                };
                let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                    label: Some("drop shadow accum"),
                    color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                        view: &accum.view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: rune_gpu::Operations { load, store: rune_gpu::StoreOp::Store },
                    })],
                    ..Default::default()
                });
                pass.set_viewport(0.0, 0.0, acc_vp[0], acc_vp[1], 0.0, 1.0);
                pass.set_pipeline(comp_pipeline);
                pass.set_bind_group(0, &target.composite, &[]);
                pass.set_bind_group(1, &batch.comp_bind, &[comp_off]);
                pass.set_vertex_buffer(0, quad);
                pass.draw(0..4, 0..1);
                wrote_accum = true;
            }
            if wrote_accum {
                let seq = self.layers.encode_tracker.alloc_seq();
                accum.encode_sync.on_record(seq);
                recorded_targets.push((Arc::clone(&accum.encode_sync), seq));
            }
        }
        self.record_drop_shadow_readers(encoder, active, &written_cache[..written_len], wrote_accum);
    }

    fn draw_drop_shadow_pass_with_bind(
        &self,
        pass: &mut rune_gpu::RenderPass<'_>,
        format: rune_gpu::TextureFormat,
        blend: BlendMode,
        target: &Target,
        group0_bind: &rune_gpu::BindGroup,
        layer_index: usize,
    ) {
        let _ = self.draw_drop_shadow_pass_inner(pass, format, blend, target, group0_bind, layer_index);
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(in crate::layers) trait LayersDropShadowEncodeLayerFxExt {
    fn encode_drop_shadow_blurs(&self, p0: &mut rune_gpu::CommandEncoder, p1: usize, p2: &Target, p3: &mut SmallBuf<(Arc<TargetEncodeSync>, u64), 8>);
    fn draw_drop_shadow_pass_with_bind(&self, p0: &mut rune_gpu::RenderPass<'_>, p1: rune_gpu::TextureFormat, p2: BlendMode, p3: &Target, p4: &rune_gpu::BindGroup, p5: usize);
}

impl LayersDropShadowEncodePrivFxExt for crate::Renderer {

    fn record_drop_shadow_readers(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        active: &ActiveDropShadow,
        written_cache: &[usize],
        wrote_accum: bool,
    ) {
        let Some(fx) = self.layers.fx.layers_ref() else { return };
        let mut seen = [0usize; MAX_DROP_SHADOWS];
        let mut seen_len = 0usize;
        let mut register = |ci: usize| {
            if written_cache.contains(&ci) || seen[..seen_len].contains(&ci) { return; }
            if let Some(entry) = fx.drop_shadow.cache.get(ci) {
                if seen_len < seen.len() { seen[seen_len] = ci; seen_len += 1; }
                self.layers.encode_tracker.record_reader(encoder, Arc::clone(&entry.encode_sync));
            }
        };
        match &active.comp_bind {
            CompositeBindRef::Zero => {}
            CompositeBindRef::Single(ci) => register(*ci),
            CompositeBindRef::Multi { cache_indices, .. } => {
                for &ci in cache_indices.iter().flatten() { register(ci); }
            }
        }
        if wrote_accum && let Some(accum) = &active.accum {
            for batch in &accum.batches {
                for &ci in batch.cache_indices.iter().flatten() { register(ci); }
            }
        }
    }

    fn drop_shadow_encoder_tracked(&self, layer_index: usize) -> bool {
        if self.uploads.outstanding_encoders.load(Ordering::Acquire) > 0 { return true; }
        let Some(fx) = self.layers.fx.layers_ref() else { return true };
        let ds = &fx.drop_shadow;
        let Some(active) = ds.get(layer_index) else { return true };
        match &active.comp_bind {
            CompositeBindRef::Zero => false,
            CompositeBindRef::Single(ci) => ds.cache.get(*ci).is_some_and(|e| sync_busy(&e.encode_sync)),
            CompositeBindRef::Multi { cache_indices, .. } => {
                cache_indices.iter().flatten().all(|&ci| ds.cache.get(ci).is_some_and(|e| sync_busy(&e.encode_sync)))
                    && active.accum.as_ref().is_none_or(|a| sync_busy(&a.encode_sync))
                    && (cache_indices.iter().any(Option::is_some) || active.accum.is_some())
            }
        }
    }

    fn mark_borrowed_drop_shadow_read(&self, layer_index: usize) {
        let Some(fx) = self.layers.fx.layers_ref() else { return };
        let ds = &fx.drop_shadow;
        let Some(active) = ds.get(layer_index) else { return };
        ds.borrowed_read_pending.store(true, Ordering::Release);
        match &active.comp_bind {
            CompositeBindRef::Zero => {}
            CompositeBindRef::Single(ci) => {
                if let Some(e) = ds.cache.get(*ci) { e.borrowed_read.store(true, Ordering::Release); }
            }
            CompositeBindRef::Multi { cache_indices, .. } => {
                for &ci in cache_indices.iter().flatten() {
                    if let Some(e) = ds.cache.get(ci) { e.borrowed_read.store(true, Ordering::Release); }
                }
            }
        }
        if let Some(acc) = &active.accum {
            acc.borrowed_read.store(true, Ordering::Release);
        }
    }

    fn run_alpha_blur_pass(
        encoder: &mut rune_gpu::CommandEncoder,
        pipeline: &rune_gpu::RenderPipeline,
        dest: &rune_gpu::TextureView,
        bind: &rune_gpu::BindGroup,
        dyn_offset: u32,
        used: [f32; 2],
    ) {
        let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: Some("drop shadow alpha blur"),
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: dest,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations {
                    load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT),
                    store: rune_gpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        pass.set_viewport(0.0, 0.0, used[0], used[1], 0.0, 1.0);
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, bind, &[dyn_offset]);
        pass.draw(0..3, 0..1);
    }

    fn draw_drop_shadow_pass_inner(
        &self,
        pass: &mut rune_gpu::RenderPass<'_>,
        format: rune_gpu::TextureFormat,
        blend: BlendMode,
        target: &Target,
        group0_bind: &rune_gpu::BindGroup,
        layer_index: usize,
    ) -> bool {
        let Some(fx) = self.layers.fx.layers_ref() else {
            debug_assert!(false, "prepared drop shadow composite cache");
            return false;
        };
        let Some(pipes) = fx.drop_shadow.pipelines.as_ref() else {
            debug_assert!(false, "prepared drop shadow composite cache");
            return false;
        };
        let Some(pipeline) = pipes.get_composite(format, blend) else {
            debug_assert!(false, "prepared drop shadow composite pipeline");
            return false;
        };
        let Some(active) = fx.drop_shadow.get(layer_index) else {
            return false;
        };
        let Some(comp_off) = pipes.comp_offset_checked(active.comp_uniform_idx) else {
            return false;
        };
        let comp_gen = pipes.slab_gen;
        let comp_bind = match &active.comp_bind {
            CompositeBindRef::Zero => {
                let Some((_, b)) = pipes.zero_blur_composite_bind.as_ref().filter(|(g, _)| *g == comp_gen) else {
                    return false;
                };
                b
            }
            CompositeBindRef::Single(ci) => {
                let Some((_, b)) = fx.drop_shadow
                    .cache
                    .get(*ci)
                    .and_then(|e| e.single_composite_bind.as_ref())
                    .filter(|(g, _)| *g == comp_gen)
                else {
                    return false;
                };
                b
            }
            CompositeBindRef::Multi { bind, .. } => bind,
        };
        let Some(quad) = fx.slabs.quad_slice(target.slab_slot.index()) else {
            return false;
        };
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, group0_bind, &[]);
        pass.set_bind_group(1, comp_bind, &[comp_off]);
        pass.set_vertex_buffer(0, quad);
        pass.draw(0..4, 0..1);
        true
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
trait LayersDropShadowEncodePrivFxExt {
    fn record_drop_shadow_readers(&self, p0: &mut rune_gpu::CommandEncoder, p1: &ActiveDropShadow, p2: &[usize], p3: bool);
    fn drop_shadow_encoder_tracked(&self, p0: usize) -> bool;
    fn mark_borrowed_drop_shadow_read(&self, p0: usize);
    fn run_alpha_blur_pass(p0: &mut rune_gpu::CommandEncoder, p1: &rune_gpu::RenderPipeline, p2: &rune_gpu::TextureView, p3: &rune_gpu::BindGroup, p4: u32, p5: [f32; 2]);
    fn draw_drop_shadow_pass_inner(&self, p0: &mut rune_gpu::RenderPass<'_>, p1: rune_gpu::TextureFormat, p2: BlendMode, p3: &Target, p4: &rune_gpu::BindGroup, p5: usize) -> bool;
}
