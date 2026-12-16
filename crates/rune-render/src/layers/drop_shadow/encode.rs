//! Alpha-blur pass encoding and drop-shadow layer compositing.

use std::sync::Arc;
#[cfg(any(test, feature = "test-hooks"))]
use std::sync::atomic::Ordering;

use super::checked_viewport;
use super::gpu::CompositeBindRef;
use crate::layers::Target;
use crate::layers::encode::TargetEncodeSync;
use crate::pass::ActivePass;
use crate::{BlendMode, Renderer};

impl Renderer {
    /// Runs any cache-missed alpha-blur passes (registering each `R8Unorm` target in
    /// `recorded_targets` so it only becomes cache-reusable once this command encoder passes
    /// through `before_submit` and is not dropped) and any >4-sigma shadow accumulation batches
    /// for drop-shadow layer `layer_index` right after its sharp subtree rendered into `target.view`.
    pub(in crate::layers) fn encode_drop_shadow_blurs(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        layer_index: usize,
        target: &Target,
        recorded_targets: &mut Vec<(Arc<TargetEncodeSync>, u64)>,
    ) {
        let Some(active) = self.layers.drop_shadow.get(layer_index) else {
            return;
        };
        if active.blur_jobs.is_empty() && active.accum.is_none() {
            return;
        }
        let Some(pipes) = self.layers.drop_shadow.pipelines.as_ref() else {
            return;
        };
        let blur_gen = pipes.blur_slab_gen;
        if !active.blur_jobs.is_empty()
            && let (Some(blur_pipeline), Some(work)) = (
                pipes.blur_pipeline.as_ref(),
                self.layers.drop_shadow.work_r8.as_ref(),
            )
            && let Some((_, work_bind)) = work.bind.as_ref().filter(|(g, _)| *g == blur_gen)
        {
            let work_size = [work.texture.width(), work.texture.height()];
            let mut wrote_work = false;
            for job in &active.blur_jobs {
                let Some(entry) = self.layers.drop_shadow.cache.get(job.cache_idx) else { continue };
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
                    self.layers.drop_shadow.blur_passes_encoded.fetch_add(2, Ordering::Relaxed);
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
                    self.layers.drop_shadow.blur_passes_encoded.fetch_add(3, Ordering::Relaxed);
                }
                let seq = self.layers.encode_tracker.alloc_seq();
                entry.encode_sync.on_record(seq);
                recorded_targets.push((Arc::clone(&entry.encode_sync), seq));
            }
            if wrote_work {
                let seq = self.layers.encode_tracker.alloc_seq();
                work.encode_sync.on_record(seq);
                recorded_targets.push((Arc::clone(&work.encode_sync), seq));
            }
        }
        if let Some(accum) = &active.accum
            && let Some(acc_vp) = checked_viewport(accum.used, [accum.texture.width(), accum.texture.height()])
            && let (Some(comp_pipeline), Some(quad)) = (
                pipes.get_composite(self.layer_format(), BlendMode::Normal),
                self.layers.slabs.quad_slice(target.slab_slot.index()),
            )
        {
            let mut wrote_accum = false;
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

    /// Composites a drop-shadow isolated layer (shadows under sharp layer) into `pass`.
    pub fn draw_drop_shadow_layer(
        &self,
        pass: &mut ActivePass<'_, '_>,
        format: rune_gpu::TextureFormat,
        blend: BlendMode,
        target: &Target,
        layer_index: usize,
    ) {
        self.draw_drop_shadow_pass(pass, format, blend, target, layer_index);
    }

    pub(crate) fn draw_drop_shadow_pass(
        &self,
        pass: &mut rune_gpu::RenderPass<'_>,
        format: rune_gpu::TextureFormat,
        blend: BlendMode,
        target: &Target,
        layer_index: usize,
    ) {
        self.draw_drop_shadow_pass_with_bind(pass, format, blend, target, &target.composite, layer_index);
    }

    pub(in crate::layers) fn draw_drop_shadow_pass_with_bind(
        &self,
        pass: &mut rune_gpu::RenderPass<'_>,
        format: rune_gpu::TextureFormat,
        blend: BlendMode,
        target: &Target,
        group0_bind: &rune_gpu::BindGroup,
        layer_index: usize,
    ) {
        let Some(pipes) = self.layers.drop_shadow.pipelines.as_ref() else {
            debug_assert!(false, "prepared drop shadow composite cache");
            return;
        };
        let Some(pipeline) = pipes.get_composite(format, blend) else {
            debug_assert!(false, "prepared drop shadow composite pipeline");
            return;
        };
        let Some(active) = self.layers.drop_shadow.get(layer_index) else {
            return;
        };
        let Some(comp_off) = pipes.comp_offset_checked(active.comp_uniform_idx) else {
            return;
        };
        let comp_gen = pipes.comp_slab_gen;
        let comp_bind = match &active.comp_bind {
            CompositeBindRef::Zero => {
                let Some((_, b)) = pipes.zero_blur_composite_bind.as_ref().filter(|(g, _)| *g == comp_gen) else {
                    return;
                };
                b
            }
            CompositeBindRef::Single(ci) => {
                let Some((_, b)) = self
                    .layers
                    .drop_shadow
                    .cache
                    .get(*ci)
                    .and_then(|e| e.single_composite_bind.as_ref())
                    .filter(|(g, _)| *g == comp_gen)
                else {
                    return;
                };
                b
            }
            CompositeBindRef::Multi(b) => b,
        };
        let Some(quad) = self.layers.slabs.quad_slice(target.slab_slot.index()) else {
            return;
        };
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, group0_bind, &[]);
        pass.set_bind_group(1, comp_bind, &[comp_off]);
        pass.set_vertex_buffer(0, quad);
        pass.draw(0..4, 0..1);
    }
}
