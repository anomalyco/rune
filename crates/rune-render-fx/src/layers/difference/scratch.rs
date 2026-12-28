//! Pooled scratch-target backdrop blending for specialized isolated layers (transformed, masked,
//! filtered, motion-blurred, or drop-shadowed) carrying a [`BlendMode::reads_backdrop`] mode.
//!
//! Renders the specialized layer with [`BlendMode::Normal`] into a transparent scratch texture at
//! the active target's exact viewport/projection during `ActivePass::split_raw`, then composites
//! the scissored screen-space bounding box over the copied backdrop using the shared runtime-WGSL
//! blend equations. Zero precompiled shader archives change.

use super::super::scroll_fade_blur::scissor_for_rect_bounded;
use super::super::*;
use super::{BLEND_MATH_WGSL, fragment_entry};

const SCRATCH_HEAD_WGSL: &str = r#"
@group(0) @binding(3) var<uniform> projection: vec4<f32>;
@group(1) @binding(0) var backdrop: texture_2d<f32>;
@group(1) @binding(1) var scratch: texture_2d<f32>;

struct Out {
    @builtin(position) pos: vec4<f32>,
};

@vertex
fn vs_full(@builtin(vertex_index) vi: u32) -> Out {
    let x = f32((vi << 1u) & 2u) * 2.0 - 1.0;
    let y = 1.0 - f32(vi & 2u) * 2.0;
    var o: Out;
    o.pos = vec4<f32>(x, y, 0.0, 1.0);
    return o;
}

fn load_src(i: Out) -> vec4<f32> {
    let dims = vec2<i32>(textureDimensions(scratch, 0));
    let c = vec2<i32>(floor(i.pos.xy));
    if (any(c < vec2<i32>(0)) || any(c >= dims)) {
        return vec4<f32>(0.0);
    }
    return textureLoad(scratch, c, 0);
}

fn load_dst(i: Out) -> vec4<f32> {
    let screen = i.pos.xy + projection.xy;
    let dims = vec2<i32>(textureDimensions(backdrop, 0));
    let c = clamp(vec2<i32>(floor(screen)), vec2<i32>(0), max(dims - vec2<i32>(1), vec2<i32>(0)));
    return textureLoad(backdrop, c, 0);
}

fn finish_blend(_i: Out, out_c: vec4<f32>) -> vec4<f32> {
    return out_c;
}
"#;

struct ScratchTarget {
    format: rune_gpu::TextureFormat,
    size: [u32; 2],
    _texture: rune_gpu::Texture,
    view: rune_gpu::TextureView,
    bind_group: Option<rune_gpu::BindGroup>,
}

pub(super) struct ScratchState {
    bg_layout: rune_gpu::BindGroupLayout,
    layout: rune_gpu::PipelineLayout,
    shader: Option<crate::dxbc::Shaders>,
    entries: Vec<(rune_gpu::TextureFormat, BlendMode, rune_gpu::RenderPipeline)>,
    targets: Vec<ScratchTarget>,
    unavailable: bool,
}

impl ScratchState {
    pub(super) fn new(device: &rune_gpu::Device, bind_layout: &rune_gpu::BindGroupLayout) -> Self {
        let tex_entry = |binding| rune_gpu::BindGroupLayoutEntry {
            binding,
            visibility: rune_gpu::ShaderStages::FRAGMENT,
            ty: rune_gpu::BindingType::Texture {
                sample_type: rune_gpu::TextureSampleType::Float { filterable: false },
                view_dimension: rune_gpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let bg_layout = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
            label: Some("backdrop blend scratch bind layout"),
            entries: &[tex_entry(0), tex_entry(1)],
        });
        let layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
            label: Some("backdrop blend scratch composite"),
            bind_group_layouts: &[Some(bind_layout), Some(&bg_layout)],
            immediate_size: 0,
        });
        Self {
            bg_layout,
            layout,
            shader: None,
            entries: Vec::new(),
            targets: Vec::new(),
            unavailable: false,
        }
    }

    #[inline]
    pub(super) fn drop_shader_module(&mut self) {
        self.shader = None;
    }

    #[inline]
    pub(super) fn clear_bindings(&mut self) {
        for t in &mut self.targets {
            t.bind_group = None;
        }
    }

    #[inline]
    pub(super) fn clear_targets(&mut self) {
        self.targets.clear();
    }

    fn ensure_pipeline(
        &mut self,
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
        mode: BlendMode,
    ) -> bool {
        if self.unavailable {
            return false;
        }
        let Some(entry) = fragment_entry(mode) else {
            return false;
        };
        if self.entries.iter().any(|(f, m, _)| *f == format && *m == mode) {
            return true;
        }
        if self.shader.is_none() && !super::super::filter::can_compile_runtime_wgsl(device) {
            self.unavailable = true;
            return false;
        }
        let pipeline_cache = super::super::super::pipelines::cache::borrow_pipeline_cache(device);
        let built = crate::shader_check::checked_sync(device, || {
            let shaders = match &self.shader {
                Some(existing) => existing.clone(),
                None => {
                    let wgsl = [SCRATCH_HEAD_WGSL, "\n", BLEND_MATH_WGSL].concat();
                    crate::dxbc::Shaders::from_flat_wgsl(
                        device,
                        Some("backdrop blend scratch composite"),
                        &wgsl,
                    )
                }
            };
            let pipeline = shaders.create_render_pipeline(
                device,
                &crate::dxbc::RenderPipelineSpec {
                    label: Some("backdrop blend scratch composite"),
                    layout: Some(&self.layout),
                    vertex_entry: Some("vs_full"),
                    vertex_buffers: &[],
                    primitive: rune_gpu::PrimitiveState::default(),
                    fragment_entry: Some(entry),
                    fragment_constants: &[],
                    targets: &[Some(rune_gpu::ColorTargetState {
                        format,
                        blend: None,
                        write_mask: rune_gpu::ColorWrites::ALL,
                    })],
                    cache: pipeline_cache.as_deref(),
                },
            );
            (shaders, pipeline)
        });
        match built {
            Ok((shaders, pipeline)) => {
                if self.shader.is_none() {
                    self.shader = Some(shaders);
                }
                self.entries.push((format, mode, pipeline));
                true
            }
            Err(_) => {
                self.unavailable = true;
                self.shader = None;
                false
            }
        }
    }

    pub(super) fn sync(
        &mut self,
        device: &rune_gpu::Device,
        backdrops: &[pass::Backdrop],
        mode_bits: u32,
        max_size: [u32; 2],
    ) {
        self.clear_bindings();
        if self.unavailable || mode_bits == 0 || max_size[0] == 0 || max_size[1] == 0 {
            self.targets.clear();
            return;
        }
        let limit = device.limits().max_texture_dimension_2d.max(1);
        let need = [max_size[0].clamp(1, limit), max_size[1].clamp(1, limit)];
        let need_area = u64::from(need[0]) * u64::from(need[1]);
        self.targets.retain(|t| backdrops.iter().any(|bd| bd.origin == [0, 0] && bd.format == t.format));
        for bd in backdrops {
            if bd.origin != [0, 0] {
                continue;
            }
            let mut any_ready = false;
            for mode in BlendMode::ALL {
                if (mode_bits & (1u32 << mode.as_u8())) != 0
                    && self.ensure_pipeline(device, bd.format, mode)
                {
                    any_ready = true;
                }
            }
            if !any_ready {
                continue;
            }
            let reuse = self.targets.iter().position(|t| t.format == bd.format).and_then(|pos| {
                let have = self.targets[pos].size;
                let have_area = u64::from(have[0]) * u64::from(have[1]);
                (have[0] >= need[0] && have[1] >= need[1] && have_area <= need_area.saturating_mul(4))
                    .then_some(pos)
            });
            let pos = if let Some(pos) = reuse {
                pos
            } else {
                self.targets.retain(|t| t.format != bd.format);
                let texture = device.create_texture(&rune_gpu::TextureDescriptor {
                    label: Some("backdrop blend scratch"),
                    size: rune_gpu::Extent3d {
                        width: need[0],
                        height: need[1],
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: rune_gpu::TextureDimension::D2,
                    format: bd.format,
                    usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
                        | rune_gpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                });
                let view = texture.create_view(&rune_gpu::TextureViewDescriptor::default());
                self.targets.push(ScratchTarget {
                    format: bd.format,
                    size: need,
                    _texture: texture,
                    view,
                    bind_group: None,
                });
                self.targets.len() - 1
            };
            let bg = device.create_bind_group(&rune_gpu::BindGroupDescriptor {
                label: Some("backdrop blend scratch textures"),
                layout: &self.bg_layout,
                entries: &[
                    rune_gpu::BindGroupEntry {
                        binding: 0,
                        resource: rune_gpu::BindingResource::TextureView(&bd.view),
                    },
                    rune_gpu::BindGroupEntry {
                        binding: 1,
                        resource: rune_gpu::BindingResource::TextureView(&self.targets[pos].view),
                    },
                ],
            });
            self.targets[pos].bind_group = Some(bg);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_draw(
        &self,
        renderer: &Renderer,
        pass: &mut ActivePass<'_, '_>,
        format: rune_gpu::TextureFormat,
        mode: BlendMode,
        target: Option<usize>,
        l: &plan::Layer,
        rect: [f32; 4],
        t: &Target,
        draw_into: impl FnOnce(&mut rune_gpu::RenderPass<'_>),
    ) -> bool {
        let Some(pipeline) = self
            .entries
            .iter()
            .find(|(f, m, _)| *f == format && *m == mode)
            .map(|(_, _, p)| p)
        else {
            return false;
        };
        let Some(entry) = self.targets.iter().find(|s| s.format == format) else {
            return false;
        };
        let Some(bg) = entry.bind_group.as_ref() else {
            return false;
        };
        if !renderer.backdrops.iter().any(|b| b.format == format && b.origin == [0, 0]) {
            return false;
        }
        let (origin, size) = renderer.target_frame(target);
        if size[0] == 0 || size[1] == 0 {
            return true;
        }
        if entry.size[0] < size[0] || entry.size[1] < size[1] {
            return false;
        }
        let copy = specialized_screen_bounds(l, rect, origin, size);
        let outer = pass.scissor();
        let Some(sc) = scissor_for_rect_bounded(copy, origin, size, outer, pass.bound()) else {
            // Every `reads_backdrop()` mode preserves transparent source, so a fully clipped-out
            // layer contributes nothing to the destination.
            return true;
        };
        let split_ok = pass
            .split_raw(renderer, format, origin, size, target.is_some(), Some(&[copy]), |encoder, _| {
                renderer.frame_draw_counters.add_pass();
                let mut sp = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                    label: Some("backdrop blend scratch"),
                    color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                        view: &entry.view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: rune_gpu::Operations {
                            load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT),
                            store: rune_gpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                sp.set_viewport(0.0, 0.0, size[0] as f32, size[1] as f32, 0.0, 1.0);
                sp.set_scissor_rect(sc[0], sc[1], sc[2], sc[3]);
                draw_into(&mut sp);
            })
            .is_some();
        if !split_ok {
            return false;
        }
        pass.set_scissor(Some(sc), size);
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &t.composite, &[]);
        pass.set_bind_group(1, bg, &[]);
        renderer.frame_draw_counters.add_draws(1);
        pass.draw(0..3, 0..1);
        pass.set_scissor(outer, size);
        true
    }
}

fn specialized_screen_bounds(
    l: &plan::Layer,
    rect: [f32; 4],
    origin: [f32; 2],
    size: [u32; 2],
) -> [f32; 4] {
    let base = [rect[0], rect[1], rect[0] + rect[2], rect[1] + rect[3]];
    let mut b = match l.turn {
        Some(lt) if base[2] > base[0] && base[3] > base[1] => lt.forward_bounds(base),
        _ => base,
    };
    let rx = l.motion_blur_reach[0].ceil().max(0.0);
    let ry = l.motion_blur_reach[1].ceil().max(0.0);
    let [dsl, dst, dsr, dsb] = l.drop_shadow_reach.map(|v| v.ceil().max(0.0));
    b = [
        b[0] - rx - dsl - 1.0,
        b[1] - ry - dst - 1.0,
        b[2] + rx + dsr + 1.0,
        b[3] + ry + dsb + 1.0,
    ];
    if l.clip != NO_CLIP {
        b = [
            b[0].max(l.clip[0] - 1.0),
            b[1].max(l.clip[1] - 1.0),
            b[2].min(l.clip[2] + 1.0),
            b[3].min(l.clip[3] + 1.0),
        ];
    }
    if !b.iter().all(|v| v.is_finite()) {
        return [origin[0], origin[1], origin[0] + size[0] as f32, origin[1] + size[1] as f32];
    }
    b
}
