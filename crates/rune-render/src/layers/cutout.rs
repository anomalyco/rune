//! Inline fast path for leaf `El::cutout_circle` / `El::cutout_circles` scopes.
//!
//! When a cutout layer (or up to [`MAX_INLINE_CUTOUT_HOLES`] nested cutout layers) wraps a single
//! leaf `Kind::Rect` or `Kind::Image` with no children, no native surfaces, and no other layer
//! effects, this module evaluates the cutout(s) and outer layer clip directly in the enclosing
//! render pass via a lazy dedicated WGSL pipeline. That eliminates per-avatar offscreen targets,
//! render passes, slab slots, and `Feature::Isolation` pipeline compilation while leaving
//! `shader.wgsl` and all precompiled `.metallib` / `.dxbc` blobs untouched.

mod wgsl;

use std::mem::{offset_of, size_of};
use std::num::NonZeroU64;

use bytemuck::{Pod, Zeroable};

use super::*;

/// Maximum nested circular cutouts folded into one inline leaf draw.
pub const MAX_INLINE_CUTOUT_HOLES: usize = 4;

/// Role of a planned [`Layer`] in the inline leaf cutout fast path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InlineCutout {
    /// Not handled inline; falls back to normal layer planning.
    #[default]
    None,
    /// Outermost eligible cutout layer owning `Layers::inline_cutouts[slot]`.
    Root(u32),
    /// Inner nested cutout layer absorbed into its ancestor `Root`.
    Child,
}

/// One resolved inline leaf cutout draw prepared during `prepare_layers_inner`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InlineCutoutDraw {
    /// Index of the opening outermost `Kind::Layer` marker in the frame's `Instance` stream.
    pub layer_instance: u32,
    /// Index of the single leaf `Kind::Rect` or `Kind::Image` instance to draw.
    pub leaf_instance: u32,
    /// Whether `leaf_instance` is `Kind::Image` (`false` for `Kind::Rect`).
    pub leaf_is_image: bool,
    /// Image atlas page index when `leaf_is_image` is `true`, else `0`.
    pub image_page: u32,
    /// Outer cutout layer clip `[x0, y0, x1, y1]` in window device pixels.
    pub layer_clip: [f32; 4],
    /// Outer cutout layer packed fade/rounded-clip words.
    pub layer_fade: [u32; 4],
    /// Number of active circular holes (`1..=MAX_INLINE_CUTOUT_HOLES`).
    pub hole_count: u8,
    /// Circular cutout holes `[cx, cy, r_in, r_out]` in window device pixels.
    pub holes: [[f32; 4]; MAX_INLINE_CUTOUT_HOLES],
}

impl InlineCutoutDraw {
    /// Packs this inline cutout into its 112-byte GPU uniform block.
    #[inline]
    pub fn to_uniforms(&self) -> InlineCutoutUniforms {
        InlineCutoutUniforms {
            layer_clip: self.layer_clip,
            layer_fade: self.layer_fade,
            hole_meta: [u32::from(self.hole_count), 0, 0, 0],
            holes: self.holes,
        }
    }
}

/// GPU uniform block matching `InlineCutoutUniforms` in `wgsl::WGSL`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct InlineCutoutUniforms {
    pub layer_clip: [f32; 4],
    pub layer_fade: [u32; 4],
    pub hole_meta: [u32; 4],
    pub holes: [[f32; 4]; MAX_INLINE_CUTOUT_HOLES],
}

const _: () = {
    assert!(size_of::<InlineCutoutUniforms>() == 112);
    assert!(offset_of!(InlineCutoutUniforms, layer_clip) == 0);
    assert!(offset_of!(InlineCutoutUniforms, layer_fade) == 16);
    assert!(offset_of!(InlineCutoutUniforms, hole_meta) == 32);
    assert!(offset_of!(InlineCutoutUniforms, holes) == 48);
};

/// Full WGSL source (`clip.wgsl` + inline cutout leaf shader).
pub fn source() -> String {
    format!("{}\n{}", crate::uber_wgsl::CLIP, wgsl::WGSL)
}

fn make_uniform_slab(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    stride: u32,
    capacity: usize,
) -> (rune_staging::OwnedBuffer, wgpu::BindGroup) {
    let size = (u64::from(stride) * capacity.max(1) as u64).max(size_of::<InlineCutoutUniforms>() as u64);
    let buffer = rune_staging::OwnedBuffer::from(device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("inline cutout uniforms"),
        size,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    }));
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("inline cutout bind group"),
        layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer: &buffer,
                offset: 0,
                size: NonZeroU64::new(size_of::<InlineCutoutUniforms>() as u64),
            }),
        }],
    });
    (buffer, bind_group)
}

/// Lazily compiled per-format pipelines and dynamic-offset uniform slab for inline leaf cutouts.
pub struct InlineCutoutPipelines {
    layout: wgpu::PipelineLayout,
    cutout_layout: wgpu::BindGroupLayout,
    shader: Option<crate::dxbc::TrackedShader>,
    entries: Vec<(wgpu::TextureFormat, wgpu::RenderPipeline)>,
    stride: u32,
    capacity: usize,
    uniforms: rune_staging::OwnedBuffer,
    pub bind_group: wgpu::BindGroup,
    upload_meta: super::descriptor::SlotMeta,
}

impl InlineCutoutPipelines {
    #[inline]
    pub fn uniform_bytes(&self) -> u64 {
        self.uniforms.size()
    }

    pub fn new(device: &wgpu::Device, bind_layout: &wgpu::BindGroupLayout) -> Self {
        let cutout_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("inline cutout bind layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: NonZeroU64::new(size_of::<InlineCutoutUniforms>() as u64),
                },
                count: None,
            }],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("inline cutout leaf"),
            bind_group_layouts: &[Some(bind_layout), Some(&cutout_layout)],
            immediate_size: 0,
        });
        let align = device.limits().min_uniform_buffer_offset_alignment.max(1);
        let stride = (size_of::<InlineCutoutUniforms>() as u32).next_multiple_of(align);
        let capacity = 32;
        let (uniforms, bind_group) = make_uniform_slab(device, &cutout_layout, stride, capacity);
        Self {
            layout,
            cutout_layout,
            shader: None,
            entries: Vec::new(),
            stride,
            capacity,
            uniforms,
            bind_group,
            upload_meta: super::descriptor::SlotMeta::new(),
        }
    }

    #[inline]
    pub fn forget_descriptors(&mut self) {
        self.upload_meta.invalidate();
    }

    #[inline]
    pub fn is_confirmed_for(&self, ctx: super::descriptor::DescriptorCtx) -> bool {
        self.upload_meta.is_confirmed_for(ctx)
    }

    pub fn drop_shader_module(&mut self) {
        self.shader = None;
    }

    pub fn ensure(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        if self.entries.iter().any(|(f, _)| *f == format) {
            return;
        }
        let shader = self.shader.get_or_insert_with(|| {
            let wgsl = source();
            crate::dxbc::TrackedShader::from_wgsl(device, Some("inline cutout leaf"), &wgsl)
        });
        let pipeline_cache = super::super::pipelines::cache::borrow_pipeline_cache(device);
        let pipeline = shader.create_render_pipeline(
            device,
            &crate::dxbc::RenderPipelineSpec {
                label: Some("inline cutout leaf"),
                layout: Some(&self.layout),
                vertex_entry: Some("vs"),
                vertex_buffers: &[Some(super::super::metallib::uber_vertex_layout())],
                primitive: super::super::metallib::uber_primitive(),
                fragment_entry: Some("fs"),
                fragment_constants: &[],
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(super::super::blend_state(Blend::SourceOver)),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                cache: pipeline_cache.as_deref(),
            },
        );
        super::super::pipelines::cache::note_pipeline_compiled(device);
        self.entries.push((format, pipeline));
    }

    pub fn ensure_for_format(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        self.ensure(device, format);
    }

    pub fn upload(
        &mut self,
        device: &wgpu::Device,
        staging: &rune_staging::Staging,
        draws: &[InlineCutoutDraw],
        ctx: super::descriptor::DescriptorCtx,
        commit: &mut super::descriptor::DescriptorCommit,
    ) {
        if draws.is_empty() {
            return;
        }
        if draws.len() > self.capacity {
            let new_cap = draws.len().next_power_of_two().max(32);
            let (uniforms, bind_group) = make_uniform_slab(device, &self.cutout_layout, self.stride, new_cap);
            self.uniforms = uniforms;
            self.bind_group = bind_group;
            self.capacity = new_cap;
            self.upload_meta.on_new_buffer();
            self.upload_meta.reset();
        }
        for (idx, draw) in draws.iter().enumerate() {
            let u = draw.to_uniforms();
            let offset = u64::from(self.stride) * (idx as u64);
            staging.write_buffer(&self.uniforms, offset, bytemuck::bytes_of(&u));
        }
        if !ctx.device_lost {
            self.upload_meta.stage_new_value(ctx);
            self.upload_meta.record_flushed_write(ctx, commit);
        } else {
            self.upload_meta.invalidate();
        }
    }

    #[inline]
    pub fn get(&self, format: wgpu::TextureFormat) -> Option<&wgpu::RenderPipeline> {
        self.entries.iter().find(|(f, _)| *f == format).map(|(_, p)| p)
    }

    #[inline]
    pub fn dynamic_offset(&self, idx: usize) -> u32 {
        (idx as u32) * self.stride
    }
}

#[inline]
fn layer_is_plain_cutout(l: &Layer) -> bool {
    l.planned == Planned::Inline
        && l.hole[3] > 0.0
        && l.hole.iter().all(|v| v.is_finite())
        && l.cache.is_none()
        && l.shader.is_none()
        && l.mask.is_none()
        && l.motion_blur.is_none()
        && l.scroll_fade_blur.is_none()
        && l.drop_shadow.is_none()
        && l.fade_stops.is_none()
        && l.opacity == 1.0
        && l.blend == Blend::SourceOver
        && l.blend_mode.is_normal()
        && !l.isolated
        && l.blur == 0.0
        && l.turn.is_none()
}

/// Identifies cutout scopes wrapping a single leaf `Kind::Rect` or `Kind::Image` (up to
/// [`MAX_INLINE_CUTOUT_HOLES`] nested circular holes) and marks them for inline rendering.
pub fn detect_inline_cutouts(
    plan: &mut [Layer],
    instances: &[Instance],
    surface_positions: &[u32],
    out: &mut Vec<InlineCutoutDraw>,
) {
    out.clear();
    let len = plan.len();
    for index in 0..len {
        if plan[index].inline_cutout != InlineCutout::None || !layer_is_plain_cutout(&plan[index]) {
            continue;
        }
        if plan[index].parent.is_some_and(|p| plan[p].blend == Blend::PlusLighter) {
            continue;
        }
        let outer_begin = plan[index].begin;
        let outer_end = plan[index].end;
        if outer_end <= outer_begin + 1 {
            continue;
        }
        if !surface_positions.is_empty() {
            let pos = surface_positions.partition_point(|&b| b <= outer_begin);
            if surface_positions.get(pos).is_some_and(|&b| b <= outer_end) {
                continue;
            }
        }
        let mut holes = [[0.0f32; 4]; MAX_INLINE_CUTOUT_HOLES];
        let mut hole_count = 0usize;
        let mut cur = index;
        let mut matched_leaf: Option<(u32, bool, u32)> = None;
        loop {
            holes[hole_count] = plan[cur].hole;
            hole_count += 1;
            let cur_begin = plan[cur].begin;
            let cur_end = plan[cur].end;
            if cur_end == cur_begin + 2 {
                let leaf_idx = cur_begin + 1;
                if let Some(leaf) = instances.get(leaf_idx as usize) {
                    match leaf.kind() {
                        Some(Kind::Rect) => matched_leaf = Some((leaf_idx, false, 0)),
                        Some(Kind::Image) => {
                            let page = leaf.params[0].max(0.0) as u32;
                            matched_leaf = Some((leaf_idx, true, page));
                        }
                        _ => {}
                    }
                }
                break;
            }
            if hole_count >= MAX_INLINE_CUTOUT_HOLES {
                break;
            }
            let next = cur + 1;
            if next >= len {
                break;
            }
            let nl = &plan[next];
            if nl.parent == Some(cur)
                && nl.begin == cur_begin + 1
                && nl.end == cur_end - 1
                && nl.clip == NO_CLIP
                && nl.fade == [0; 4]
                && layer_is_plain_cutout(nl)
            {
                cur = next;
                continue;
            }
            break;
        }
        if let Some((leaf_instance, leaf_is_image, image_page)) = matched_leaf {
            let slot = out.len() as u32;
            out.push(InlineCutoutDraw {
                layer_instance: outer_begin,
                leaf_instance,
                leaf_is_image,
                image_page,
                layer_clip: plan[index].clip,
                layer_fade: plan[index].fade,
                hole_count: hole_count as u8,
                holes,
            });
            plan[index].inline_cutout = InlineCutout::Root(slot);
            for child in (index + 1)..=cur {
                plan[child].inline_cutout = InlineCutout::Child;
            }
        }
    }
}

impl Renderer {
    /// Marks eligible leaf cutout layers in `self.layers.plan` before isolation feature checks.
    pub fn detect_inline_cutouts(&mut self, instances: &[Instance]) {
        #[cfg(feature = "media")]
        let surface_positions: Vec<u32> = match &self.surfaces {
            Some(s) if !s.is_empty() => {
                let mut pos: Vec<u32> = (0..s.len()).map(|idx| s.before_instance(idx)).collect();
                pos.sort_unstable();
                pos
            }
            _ => Vec::new(),
        };
        #[cfg(not(feature = "media"))]
        let surface_positions: [u32; 0] = [];
        detect_inline_cutouts(
            &mut self.layers.plan,
            instances,
            &surface_positions,
            &mut self.layers.inline_cutouts,
        );
    }

    /// Ensures the lazy inline cutout pipeline exists for every active target format when this
    /// frame contains at least one inline leaf cutout.
    pub fn ensure_inline_cutout_pipelines(&mut self, device: &wgpu::Device) {
        if self.layers.inline_cutouts.is_empty() {
            return;
        }
        let main_fmt = self.format;
        let layer_fmt = self.layer_format();
        let cache = self
            .layers
            .cutout
            .get_or_insert_with(|| InlineCutoutPipelines::new(device, &self.bind_layout));
        cache.ensure(device, main_fmt);
        cache.ensure(device, layer_fmt);
        for fmt in self
            .layers
            .explicit_formats
            .iter()
            .copied()
            .chain(self.extra.iter().map(|&(f, _)| f))
        {
            cache.ensure(device, fmt);
        }
    }

    /// Uploads uniform blocks for this frame's inline leaf cutouts.
    pub fn upload_inline_cutouts(&mut self, device: &wgpu::Device, staging: &rune_staging::Staging) {
        if self.layers.cutout.is_some() && !self.layers.inline_cutouts.is_empty() {
            let ctx = self.descriptor_ctx(staging);
            let layers = &mut self.layers;
            if let Some(cache) = layers.cutout.as_mut() {
                cache.upload(
                    device,
                    staging,
                    &layers.inline_cutouts,
                    ctx,
                    &mut layers.descriptor_commit,
                );
            }
        }
    }

    /// Draws an inline leaf cutout directly into `pass` using the existing frame instance buffer.
    pub fn draw_inline_cutout(
        &self,
        pass: &mut ActivePass<'_, '_>,
        format: wgpu::TextureFormat,
        slot: u32,
        target: Option<usize>,
    ) {
        let Some(cache) = self.layers.cutout.as_ref() else {
            debug_assert!(false, "prepared inline cutout pipeline cache");
            return;
        };
        let Some(pipeline) = cache.get(format) else {
            debug_assert!(false, "prepared inline cutout pipeline for format");
            return;
        };
        let Some(draw) = self.layers.inline_cutouts.get(slot as usize) else {
            debug_assert!(false, "valid inline cutout slot");
            return;
        };
        let bind = match (draw.leaf_is_image, target) {
            (true, Some(index)) => {
                let t = self.layers.targets[index].as_ref().unwrap();
                t.images
                    .get(draw.image_page as usize)
                    .and_then(Option::as_ref)
                    .unwrap_or(&t.base)
            }
            (true, None) => self
                .images
                .get(draw.image_page as usize)
                .and_then(Option::as_ref)
                .map_or(&self.bind_group, |(_, b)| b),
            (false, Some(index)) => &self.layers.targets[index].as_ref().unwrap().base,
            (false, None) => &self.bind_group,
        };
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, bind, &[]);
        pass.set_bind_group(1, &cache.bind_group, &[cache.dynamic_offset(slot as usize)]);
        pass.set_vertex_buffer(0, self.instances.slice(..));
        pass.draw(0..4, draw.leaf_instance..draw.leaf_instance + 1);
    }

    /// Draws an inline leaf cutout inside a scroll-fade-blur strip render pass.
    pub fn draw_inline_cutout_strip(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        format: wgpu::TextureFormat,
        slot: u32,
        target: &Target,
    ) {
        let Some(cache) = self.layers.cutout.as_ref() else {
            return;
        };
        let Some(pipeline) = cache.get(format) else {
            return;
        };
        let Some(draw) = self.layers.inline_cutouts.get(slot as usize) else {
            return;
        };
        let bind = if draw.leaf_is_image {
            target
                .images
                .get(draw.image_page as usize)
                .and_then(Option::as_ref)
                .unwrap_or(&target.base)
        } else {
            &target.base
        };
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, bind, &[]);
        pass.set_bind_group(1, &cache.bind_group, &[cache.dynamic_offset(slot as usize)]);
        pass.set_vertex_buffer(0, self.instances.slice(..));
        pass.draw(0..4, draw.leaf_instance..draw.leaf_instance + 1);
    }

    /// Draws an inline leaf cutout inside a blur-atlas Pass 0 capture using the hosting tile's
    /// `TileCaptureSlot` projection.
    pub(crate) fn draw_inline_cutout_into_atlas(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        format: wgpu::TextureFormat,
        slot: u32,
        tile: &super::blur_atlas::TileCaptureSlot,
    ) {
        let Some(cache) = self.layers.cutout.as_ref() else {
            return;
        };
        let Some(pipeline) = cache.get(format) else {
            return;
        };
        let Some(draw) = self.layers.inline_cutouts.get(slot as usize) else {
            return;
        };
        let bind = if draw.leaf_is_image {
            tile.images
                .get(draw.image_page as usize)
                .and_then(Option::as_ref)
                .unwrap_or(&tile.base)
        } else {
            &tile.base
        };
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, bind, &[]);
        pass.set_bind_group(1, &cache.bind_group, &[cache.dynamic_offset(slot as usize)]);
        pass.set_vertex_buffer(0, self.instances.slice(..));
        self.frame_draw_counters.add_draws(1);
        pass.draw(0..4, draw.leaf_instance..draw.leaf_instance + 1);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{KIND_IMAGE, KIND_LAYER, KIND_RECT};

    fn make_layer(begin: u32, end: u32, parent: Option<usize>, hole: [f32; 4]) -> Layer {
        Layer {
            begin,
            end,
            parent,
            edges: [0.0, 0.0, 24.0, 24.0],
            vis: [0.0, 0.0, 24.0, 24.0],
            clip: NO_CLIP,
            limit: NO_CLIP,
            fade: [0; 4],
            opacity: 1.0,
            blend: Blend::SourceOver,
            blend_mode: BlendMode::Normal,
            isolated: false,
            blur: 0.0,
            blur_atlas: false,
            shader: None,
            mask: None,
            motion_blur: None,
            motion_blur_reach: [0.0; 2],
            scroll_fade_blur: None,
            drop_shadow: None,
            drop_shadow_reach: [0.0; 4],
            fade_stops: None,
            support: 0.0,
            cache: None,
            cached_hit: false,
            planned: Planned::Inline,
            turn: None,
            free: false,
            hw_bilinear: false,
            frame: [0.0, 0.0, 24.0, 24.0],
            hole,
            inline_cutout: InlineCutout::None,
        }
    }

    fn leaf_rect() -> Instance {
        Instance {
            rect: [0.0, 0.0, 24.0, 24.0],
            radii: [12.0; 4],
            fill: [1.0, 0.0, 0.0, 1.0],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        }
    }

    fn leaf_image(page: f32) -> Instance {
        Instance {
            rect: [0.0, 0.0, 24.0, 24.0],
            radii: [12.0; 4],
            fill: [0.0, 0.0, 0.0, 1.0],
            params: [page, KIND_IMAGE, 1.0, 0.0],
            uv: [0.0, 0.0, 24.0, 24.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        }
    }

    fn layer_open(hole: [f32; 4]) -> Instance {
        Instance {
            rect: [0.0, 0.0, 24.0, 24.0],
            radii: hole,
            fill: [0.0, 0.0, 0.0, 1.0],
            params: [0.0, KIND_LAYER, 0.0, 0.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        }
    }

    #[derive(Clone, Copy)]
    struct DummyTarget(Held);
    impl Describe for DummyTarget {
        fn held(&self) -> Held {
            self.0
        }
    }

    #[test]
    fn single_leaf_rect_and_nested_image_cutouts_promote_inline() {
        let h0 = [20.0, 20.0, 4.0, 5.0];
        let h1 = [4.0, 4.0, 3.0, 4.0];
        let instances = [
            layer_open(h0),
            leaf_rect(),
            Instance::end_layer(),
            layer_open(h0),
            layer_open(h1),
            leaf_image(2.0),
            Instance::end_layer(),
            Instance::end_layer(),
        ];
        let mut plan = vec![
            make_layer(0, 2, None, h0),
            make_layer(3, 7, None, h0),
            make_layer(4, 6, Some(1), h1),
        ];
        let mut draws = Vec::new();
        detect_inline_cutouts(&mut plan, &instances, &[], &mut draws);
        assert_eq!(draws.len(), 2);
        assert_eq!(plan[0].inline_cutout, InlineCutout::Root(0));
        assert_eq!(plan[1].inline_cutout, InlineCutout::Root(1));
        assert_eq!(plan[2].inline_cutout, InlineCutout::Child);
        assert_eq!((draws[0].leaf_instance, draws[0].leaf_is_image, draws[0].hole_count), (1, false, 1));
        assert_eq!((draws[1].leaf_instance, draws[1].leaf_is_image, draws[1].image_page, draws[1].hole_count), (5, true, 2, 2));

        // Planner::decide routes inline cutouts without requiring isolation or allocating targets.
        let slots: [Option<DummyTarget>; 3] = [None, None, None];
        let pools = Pools { slots: &slots, retained: &[], spare: &[], bpp: 4 };
        let mut planner = Planner::default();
        planner.decide(&plan, &pools, 64 * 1024, false, 2048, 4096);
        assert_eq!(
            planner.dispositions,
            vec![Disposition::InlineCutout(0), Disposition::InlineCutout(1), Disposition::Skip]
        );
        assert!(planner.moves.is_empty());
    }

    #[test]
    fn multi_primitive_surfaces_and_excess_holes_fall_back_to_isolation() {
        let h = [12.0, 12.0, 4.0, 5.0];
        // Container with two primitives (e.g. parent + child): must stay isolated.
        let multi = [layer_open(h), leaf_rect(), leaf_rect(), Instance::end_layer()];
        let mut plan = vec![make_layer(0, 3, None, h)];
        let mut draws = Vec::new();
        detect_inline_cutouts(&mut plan, &multi, &[], &mut draws);
        assert!(draws.is_empty());
        assert_eq!(plan[0].inline_cutout, InlineCutout::None);

        // Single leaf with native surface inside scope: must stay isolated.
        let single = [layer_open(h), leaf_rect(), Instance::end_layer()];
        let mut plan_surf = vec![make_layer(0, 2, None, h)];
        detect_inline_cutouts(&mut plan_surf, &single, &[1], &mut draws);
        assert!(draws.is_empty());
        assert_eq!(plan_surf[0].inline_cutout, InlineCutout::None);

        // Single leaf with opacity < 1.0 or blur > 0.0: must stay isolated.
        let mut plan_blur = vec![make_layer(0, 2, None, h)];
        plan_blur[0].blur = 2.0;
        detect_inline_cutouts(&mut plan_blur, &single, &[], &mut draws);
        assert!(draws.is_empty());

        // Five nested cutout holes (> MAX_INLINE_CUTOUT_HOLES): outer falls back to isolation.
        let mut five = Vec::new();
        for _ in 0..5 {
            five.push(layer_open(h));
        }
        five.push(leaf_rect());
        for _ in 0..5 {
            five.push(Instance::end_layer());
        }
        let mut plan_five = vec![
            make_layer(0, 10, None, h),
            make_layer(1, 9, Some(0), h),
            make_layer(2, 8, Some(1), h),
            make_layer(3, 7, Some(2), h),
            make_layer(4, 6, Some(3), h),
        ];
        detect_inline_cutouts(&mut plan_five, &five, &[], &mut draws);
        assert_eq!(plan_five[0].inline_cutout, InlineCutout::None);
        // Inner 4 holes can still fold inline inside the isolated outermost layer.
        assert_eq!(plan_five[1].inline_cutout, InlineCutout::Root(0));
    }
}