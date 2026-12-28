//! Per-frame `Renderer` integration for [`RenderEffectPass`] on isolated `Kind::Layer` targets
//! tagged with [`rune_paint::LAYER_RENDER_EFFECT_PARAM`].

use std::mem::size_of;
use std::num::NonZeroU64;

use rune_paint::RenderEffectChain;

use crate::layer_blur::ScratchPool;
use crate::layers::plan::Disposition;

use super::{EffectUniforms, PlannedPass, RenderEffectPass, Slot, finalize_dest, plan_chain};

struct PreparedPass {
    bind_group: rune_gpu::BindGroup,
    dst: Slot,
    viewport: [u32; 2],
}

struct PreparedLayerEffect {
    layer_index: usize,
    format: rune_gpu::TextureFormat,
    passes: Vec<PreparedPass>,
}

/// Lazily owned [`RenderEffectPass`] plus the current frame's prepared per-layer bind groups.
#[derive(Default)]
pub struct LayerRenderEffectState {
    pass: RenderEffectPass,
    prepared: Vec<PreparedLayerEffect>,
}

impl LayerRenderEffectState {
    /// Clears prepared bind groups for the current frame (so `ScratchPool` textures are not pinned
    /// after `release_blur_pool`).
    #[inline]
    pub fn clear_prepared(&mut self) {
        self.prepared.clear();
    }

    /// Whether any prepared layer bind groups are currently retained.
    #[inline]
    pub fn has_prepared(&self) -> bool {
        !self.prepared.is_empty()
    }

    /// Drops the cached `ShaderModule` on idle trim while keeping compiled pipelines warm.
    #[inline]
    pub fn drop_shader_module(&mut self) {
        self.pass.drop_shader_module();
    }

    /// Releases prepared bind groups, auxiliary scratch textures, uniform buffers, and the cached
    /// shader module.
    pub fn release(&mut self) {
        self.prepared.clear();
        self.pass.release();
    }

    /// Logical GPU bytes held by auxiliary scratch textures (excluding shared `ScratchPool`).
    #[inline]
    pub fn aux_bytes(&self) -> u64 {
        self.pass.aux_bytes()
    }

    /// Number of auxiliary scratch textures currently allocated.
    #[inline]
    pub fn aux_allocations(&self) -> u32 {
        self.pass.aux_allocations()
    }

    /// Logical GPU bytes held by uniform buffers (active + retired this frame).
    #[inline]
    pub fn uniform_bytes(&self) -> u64 {
        self.pass.uniform_bytes()
    }

    /// Encodes the prepared in-place effect passes for `layer_index` onto `target_view`.
    /// Returns the number of render passes recorded.
    pub fn encode_layer(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        layer_index: usize,
        pool: &ScratchPool,
        target_view: &rune_gpu::TextureView,
    ) -> usize {
        let Some(entry) = self.prepared.iter().find(|e| e.layer_index == layer_index) else {
            return 0;
        };
        let Some((_, pipeline)) = self.pass.pipelines.iter().find(|(f, _)| *f == entry.format)
        else {
            return 0;
        };
        let mut count = 0usize;
        for p in &entry.passes {
            let vd = match p.dst {
                Slot::Source | Slot::Dest => Some(target_view),
                Slot::Primary => pool.primary_view(),
                Slot::Work => pool.work_view(),
                Slot::Aux(idx) => self.pass.aux.get(usize::from(idx)).map(|(_, _, v)| v),
            };
            let Some(vd) = vd else {
                return count;
            };
            let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                label: Some("layer render effect"),
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: vd,
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations {
                        load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT),
                        store: rune_gpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_viewport(0.0, 0.0, p.viewport[0] as f32, p.viewport[1] as f32, 0.0, 1.0);
            pass.set_scissor_rect(0, 0, p.viewport[0], p.viewport[1]);
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &p.bind_group, &[]);
            pass.draw(0..3, 0..1);
            count += 1;
        }
        count
    }
}

/// Returns `(need_primary, need_work)` for running `chain` in place on a `size` layer target.
pub(crate) fn scratch_needs_in_place(
    size: [u32; 2],
    chain: &RenderEffectChain,
    srgb: bool,
) -> (bool, bool) {
    if size[0] == 0 || size[1] == 0 {
        return (false, false);
    }
    let Some((mut passes, _)) = plan_chain(size, chain, srgb, true) else {
        return (false, false);
    };
    finalize_dest(&mut passes, size, true);
    let need_primary =
        passes.iter().any(|p| p.a == Slot::Primary || p.b == Slot::Primary || p.dst == Slot::Primary);
    let need_work =
        passes.iter().any(|p| p.a == Slot::Work || p.b == Slot::Work || p.dst == Slot::Work);
    (need_primary, need_work)
}

/// Plans, uploads uniforms (via `staging`), and builds bind groups for every visible
/// `Disposition::Render` layer carrying a `RenderEffectChain` in the current frame.
///
/// Must run after `paint_layers` has sized `fx.blur_pool` to cover all active render-effect
/// layers so no `ScratchPool` texture is replaced underneath a prepared bind group.
pub(crate) fn prepare_layer_render_effects(
    renderer: &mut crate::Renderer,
    device: &rune_gpu::Device,
    staging: &rune_staging::Staging,
) {
    use crate::layers::LayersFxSlotExt as _;
    let format = renderer.layer_format();
    let srgb = renderer.srgb_blend;
    let max_dim = device.limits().max_texture_dimension_2d;
    let core = &mut renderer.layers;
    let Some(fx) = core.fx.layers_mut() else {
        return;
    };
    let any_active = fx.plan.iter().enumerate().any(|(i, l)| {
        l.render_effect.is_some()
            && matches!(fx.planner.dispositions.get(i), Some(Disposition::Render { .. }))
            && fx.targets.get(i).and_then(Option::as_ref).is_some_and(|t| !t.skip_render)
    });
    if !any_active {
        if let Some(state) = fx.render_effect.as_mut() {
            state.prepared.clear();
            state.pass.begin_frame();
        }
        return;
    }

    let mut planned: Vec<(usize, Vec<PlannedPass>)> = Vec::new();
    let mut max_aux_count = 0usize;
    let mut max_aux_size = [0u32; 2];
    for (index, l) in fx.plan.iter().enumerate() {
        let Some(re_idx) = l.render_effect else { continue };
        let Some(&Disposition::Render { rect, .. }) = fx.planner.dispositions.get(index) else {
            continue;
        };
        let Some(target) = fx.targets.get(index).and_then(Option::as_ref) else { continue };
        if target.skip_render {
            continue;
        }
        let Some(draw) = core.pending_render_effects.get(re_idx) else { continue };
        let w = rect[2].round().max(0.0) as u32;
        let h = rect[3].round().max(0.0) as u32;
        if w == 0
            || h == 0
            || w > max_dim
            || h > max_dim
            || w > target.texture.width()
            || h > target.texture.height()
        {
            continue;
        }
        let chain = draw.effect_for_target([rect[0], rect[1]]);
        let Some((mut passes, aux_used)) = plan_chain([w, h], &chain, srgb, true) else {
            continue;
        };
        if passes.is_empty() {
            continue;
        }
        finalize_dest(&mut passes, [w, h], true);
        if aux_used > 0 {
            max_aux_count = max_aux_count.max(usize::from(aux_used));
            max_aux_size[0] = max_aux_size[0].max(w);
            max_aux_size[1] = max_aux_size[1].max(h);
        }
        planned.push((index, passes));
    }

    let state = fx.render_effect.get_or_insert_with(Box::default);
    state.prepared.clear();
    state.pass.begin_frame();
    if planned.is_empty() || !state.pass.ensure_pipeline(device, format) {
        return;
    }
    if max_aux_count > 0 {
        state.pass.ensure_aux(device, format, max_aux_size, max_aux_count);
    }
    let u_size = NonZeroU64::new(size_of::<EffectUniforms>() as u64);
    let pool = &fx.blur_pool;
    for (index, passes) in planned {
        let Some(target) = fx.targets.get(index).and_then(Option::as_ref) else { continue };
        let (base, stride) =
            state.pass.alloc_uniforms_with(device, &passes, |buf, off, bytes| {
                staging.write_buffer(buf, off, bytes);
            });
        let Some(bind_layout) = state.pass.bind_layout.as_ref() else { return };
        let Some(ubuf) = state.pass.uniform_buf.as_ref() else { return };
        let resolve = |slot: Slot| -> Option<&rune_gpu::TextureView> {
            match slot {
                Slot::Source | Slot::Dest => Some(&target.view),
                Slot::Primary => pool.primary_view(),
                Slot::Work => pool.work_view(),
                Slot::Aux(idx) => state.pass.aux.get(usize::from(idx)).map(|(_, _, v)| v),
            }
        };
        let mut built = Vec::with_capacity(passes.len());
        let mut ok = true;
        for (i, p) in passes.iter().enumerate() {
            let (Some(va), Some(vb), Some(_)) = (resolve(p.a), resolve(p.b), resolve(p.dst)) else {
                ok = false;
                break;
            };
            let bind_group = device.create_bind_group(&rune_gpu::BindGroupDescriptor {
                label: Some("layer render effect bind"),
                layout: bind_layout,
                entries: &[
                    rune_gpu::BindGroupEntry {
                        binding: 0,
                        resource: rune_gpu::BindingResource::TextureView(va),
                    },
                    rune_gpu::BindGroupEntry {
                        binding: 1,
                        resource: rune_gpu::BindingResource::TextureView(vb),
                    },
                    rune_gpu::BindGroupEntry {
                        binding: 2,
                        resource: rune_gpu::BindingResource::Buffer(rune_gpu::BufferBinding {
                            buffer: ubuf,
                            offset: base + (i as u64) * stride,
                            size: u_size,
                        }),
                    },
                ],
            });
            built.push(PreparedPass { bind_group, dst: p.dst, viewport: p.viewport });
        }
        if ok {
            state.prepared.push(PreparedLayerEffect { layer_index: index, format, passes: built });
        }
    }
}
