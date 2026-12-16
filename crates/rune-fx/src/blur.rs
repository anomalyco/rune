//! The backdrop blur pyramid for frosted glass: its half-resolution mip chains and
//! `FxRenderer::blur_backdrop`, which runs the dual-filter down and up passes into it.

use super::*;

/// Backdrop blur pyramid: half-resolution mip chains for the dual-filter down and up passes.
pub(super) struct BlurPyramid {
    pub(super) size: [u32; 2],
    down: Vec<rune_gpu::TextureView>,
    up: Vec<rune_gpu::TextureView>,
    /// Up chain level 0 (half resolution): what a frosted lens samples.
    pub(super) result: rune_gpu::TextureView,
    /// Down pass into mip m + 1 (from mip m); the pass into mip 0 reads the backdrop.
    down_binds: Vec<rune_gpu::BindGroup>,
    /// Up pass into mip m from down mip m + 1 (the coarsest level used) or from up mip m + 1.
    up_binds: Vec<(rune_gpu::BindGroup, Option<rune_gpu::BindGroup>)>,
}

const BLUR_MIPS: u32 = 6;

/// A blur pass's inputs; the uniform slot is a dynamic offset.
fn blur_bind(device: &rune_gpu::Device, bgl: &rune_gpu::BindGroupLayout, src: &rune_gpu::TextureView, fine: &rune_gpu::TextureView, sampler: &rune_gpu::Sampler, uniforms: &rune_gpu::Buffer) -> rune_gpu::BindGroup {
    device.create_bind_group(&rune_gpu::BindGroupDescriptor {
        label: Some("fx blur"),
        layout: bgl,
        entries: &[
            rune_gpu::BindGroupEntry { binding: 0, resource: rune_gpu::BindingResource::TextureView(src) },
            rune_gpu::BindGroupEntry { binding: 1, resource: rune_gpu::BindingResource::TextureView(fine) },
            rune_gpu::BindGroupEntry { binding: 2, resource: rune_gpu::BindingResource::Sampler(sampler) },
            rune_gpu::BindGroupEntry { binding: 3, resource: rune_gpu::BindingResource::Buffer(rune_gpu::BufferBinding { buffer: uniforms, offset: 0, size: rune_gpu::BufferSize::new(16) }) },
        ],
    })
}

impl BlurPyramid {
    pub(super) fn new(device: &rune_gpu::Device, viewport: [u32; 2], bgl: &rune_gpu::BindGroupLayout, dummy: &rune_gpu::TextureView, sampler: &rune_gpu::Sampler, uniforms: &rune_gpu::Buffer) -> BlurPyramid {
        let size = [viewport[0].div_ceil(2).max(1), viewport[1].div_ceil(2).max(1)];
        let mips = BLUR_MIPS.min(32 - size[0].max(size[1]).leading_zeros());
        let make = |label| {
            let t = device.create_texture(&rune_gpu::TextureDescriptor {
                label: Some(label),
                size: rune_gpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
                mip_level_count: mips,
                sample_count: 1,
                dimension: rune_gpu::TextureDimension::D2,
                format: rune_gpu::TextureFormat::Rgba16Float,
                usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            (0..mips)
                .map(|m| t.create_view(&rune_gpu::TextureViewDescriptor { base_mip_level: m, mip_level_count: Some(1), ..Default::default() }))
                .collect::<Vec<_>>()
        };
        let down = make("fx blur down");
        let up = make("fx blur up");
        let result = up[0].clone();
        let (down_binds, up_binds) = make_pyramid_binds(device, bgl, &down, &up, dummy, sampler, uniforms);
        BlurPyramid { size: viewport, down, up, result, down_binds, up_binds }
    }

    pub(super) fn rebind_uniforms(
        &mut self,
        device: &rune_gpu::Device,
        bgl: &rune_gpu::BindGroupLayout,
        dummy: &rune_gpu::TextureView,
        sampler: &rune_gpu::Sampler,
        uniforms: &rune_gpu::Buffer,
    ) {
        let (down_binds, up_binds) = make_pyramid_binds(device, bgl, &self.down, &self.up, dummy, sampler, uniforms);
        self.down_binds = down_binds;
        self.up_binds = up_binds;
    }
}

type UpBinds = Vec<(rune_gpu::BindGroup, Option<rune_gpu::BindGroup>)>;

fn make_pyramid_binds(
    device: &rune_gpu::Device,
    bgl: &rune_gpu::BindGroupLayout,
    down: &[rune_gpu::TextureView],
    up: &[rune_gpu::TextureView],
    dummy: &rune_gpu::TextureView,
    sampler: &rune_gpu::Sampler,
    uniforms: &rune_gpu::Buffer,
) -> (Vec<rune_gpu::BindGroup>, UpBinds) {
    let bind = |src, fine| blur_bind(device, bgl, src, fine, sampler, uniforms);
    let m = down.len();
    let down_binds = (1..m).map(|k| bind(&down[k - 1], dummy)).collect();
    let up_binds = (0..m - 1).map(|k| (bind(&down[k + 1], &down[k]), (k + 2 < m).then(|| bind(&up[k + 1], &down[k])))).collect();
    (down_binds, up_binds)
}

impl FxRenderer {
    /// Bind `backdrop` to `layer` and blur it for frosted glass (`LensParams::frost` or
    /// `FlutedGlassParams::frost` above 0), scissored to the layer.
    ///
    /// Call it after copying the backdrop for layer `layer` (for instance from the `EffectPhase::Backdrop`
    /// callback of `Renderer::draw_with_backdrop` / `Renderer::encode_layers_with_backdrop` with
    /// `EffectSite::backdrop`) and before drawing that layer, outside any render pass. Returns
    /// false (after still binding `backdrop` when the layer reads it) for non-frosted layers,
    /// viewports too small to form a pyramid, or once a frame exceeds 255 distinct fractional blur
    /// weights (same-weight and exact-mip layers share slots); a frosted lens drawn without it
    /// falls back to a small in-shader blur.
    pub fn blur_backdrop(&mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue, encoder: &mut rune_gpu::CommandEncoder, backdrop: &rune_gpu::TextureView, layer: usize) -> bool {
        let staging = self.staging(device, queue);
        self.set_layer_backdrop(device, backdrop, layer);
        let Some(Some(p)) = self.prepared.get(layer).copied() else { return false };
        let Some(mips) = self.blur.as_ref().map(|pyr| pyr.down.len()) else { return false };
        if p.blur_px <= 0.0 || mips < 2 {
            return false;
        }
        // Pyramid level (half-res mip) whose blur matches the sigma; the fraction crossfades levels.
        let level = (p.blur_px / 2.0).max(1.0).log2().clamp(0.0, (mips - 1) as f32);
        let n = (level.ceil() as usize).clamp(1, mips - 1);
        let frac = (level - (n - 1) as f32).clamp(0.0, 1.0);
        let Some(plan) = plan_blur_weight(self.blur_uniforms.is_pool(), &mut self.blur_weights, frac) else {
            return false;
        };
        if plan.promote_pool && self.blur_uniforms.ensure_pool(device) {
            let buf = self.blur_uniforms.buffer().expect("blur uniform pool");
            if let Some(pyr) = self.blur.as_mut() {
                pyr.rebind_uniforms(device, &self.blur_bgl, &self.dummy, &self.sampler, buf);
            }
            self.blur_binds.clear();
        }
        let blur_buf = self.blur_uniforms.ensure_static(device);
        let frac_slot = plan.slot;
        if plan.upload {
            staging.write_buffer(blur_buf, (frac_slot * 256) as u64, bytemuck::cast_slice(&[frac, 0.0f32, 0.0, 0.0]));
        }
        let margin = p.blur_px * 3.0 + 8.0;
        let [vw, vh] = self.viewport;
        let region = [(p.bounds[0] - margin).max(0.0), (p.bounds[1] - margin).max(0.0), (p.bounds[2] + margin).min(vw as f32), (p.bounds[3] + margin).min(vh as f32)];
        // Tell the lens shader the pyramid is ready (xf.x), and how much of it to use (xf.y).
        // Write only xf.xy (8 bytes) so xf.z (`preserve_backdrop_alpha`) stays intact.
        let xf = [1.0f32, (p.blur_px / 3.0).min(1.0)];
        let off = p.instance as usize * INST_SIZE + std::mem::offset_of!(InstRaw, xf);
        staging.write_buffer(self.insts.buffer(), off as u64, bytemuck::cast_slice(&xf));
        staging.flush(encoder);
        let scissor = |m: usize| {
            let k = (2u32 << m) as f32;
            let w = (vw.div_ceil(2) >> m).max(1);
            let h = (vh.div_ceil(2) >> m).max(1);
            let x0 = ((region[0] / k).floor() as u32).saturating_sub(2).min(w - 1);
            let y0 = ((region[1] / k).floor() as u32).saturating_sub(2).min(h - 1);
            let x1 = ((region[2] / k).ceil() as u32 + 2).min(w);
            let y1 = ((region[3] / k).ceil() as u32 + 2).min(h);
            (x0, y0, x1.max(x0 + 1) - x0, y1.max(y0 + 1) - y0)
        };
        let first = self.blur_binds.find(|k| k == backdrop, || {
            (backdrop.clone(), blur_bind(device, &self.blur_bgl, backdrop, &self.dummy, &self.sampler, blur_buf))
        });
        let pyr = self.blur.as_ref().expect("blur pyramid");
        let first = self.blur_binds.get(first);
        let cleared = &mut self.blur_cleared;
        let mut run = |pipe: &rune_gpu::RenderPipeline, dst: &rune_gpu::TextureView, bg: &rune_gpu::BindGroup, slot: usize, m: usize, attachment: u32| {
            let load = blur_load(cleared, attachment);
            let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                label: Some("fx blur"),
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: dst,
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations { load, store: rune_gpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            let (x, y, w, h) = scissor(m);
            pass.set_scissor_rect(x, y, w, h);
            pass.set_pipeline(pipe);
            pass.set_bind_group(0, bg, &[(slot * 256) as u32]);
            pass.draw(0..3, 0..1);
        };
        let [blur_down, blur_up] = self.blur_passes.get();
        for m in 0..=n {
            let bg = if m == 0 { first } else { &pyr.down_binds[m - 1] };
            run(blur_down, &pyr.down[m], bg, 0, m, m as u32);
        }
        for m in (0..n).rev() {
            let (from_down, from_up) = &pyr.up_binds[m];
            let bg = if m + 1 == n { from_down } else { from_up.as_ref().unwrap() };
            let slot = if m + 1 == n { frac_slot } else { 0 };
            run(blur_up, &pyr.up[m], bg, slot, m, 16 + m as u32);
        }
        true
    }
}
