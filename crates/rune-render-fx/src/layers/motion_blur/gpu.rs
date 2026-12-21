//! Pipeline creation (and DX12 precompiled `.dxbc` loading + ABI hashing), dynamic uniform
//! uploads, and composition for motion-blurred layers.

use super::{LayerMotionBlurDraw, MotionBlurPipelines, MotionBlurUniforms, source};
use crate::layers::{LayersFxSlotExt as _, Planned, Target};
use crate::pass::ActivePass;
use crate::{blend_mode_state, metallib, pipelines::cache};
use rune_core::BlendMode;
use std::mem::size_of;
use std::num::NonZeroU64;

const INITIAL_CAPACITY: usize = 8;

/// Group 1 bind-group layout entries for shutter motion-blurred layer composites.
pub const fn bind_entries() -> [rune_gpu::BindGroupLayoutEntry; 1] {
    [rune_gpu::BindGroupLayoutEntry {
        binding: 0,
        visibility: rune_gpu::ShaderStages::VERTEX_FRAGMENT,
        ty: rune_gpu::BindingType::Buffer {
            ty: rune_gpu::BufferBindingType::Uniform,
            has_dynamic_offset: true,
            min_binding_size: NonZeroU64::new(size_of::<MotionBlurUniforms>() as u64),
        },
        count: None,
    }]
}

/// Pipeline ABI hash for motion-blurred layer composites under Windfoil (group 0 Windfoil bindings
/// + group 1 `bind_entries` + `uber_vertex_layout` + `uber_primitive`).
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
pub const fn motion_blur_abi_hash() -> u64 {
    let group0 = crate::variant::windfoil_bind_entries();
    let group1 = bind_entries();
    metallib::multi_group_descriptor_hash(
        &[group0.as_slice(), group1.as_slice()],
        &metallib::uber_vertex_layout(),
        metallib::uber_primitive(),
        0,
    )
}

/// Compiles the motion-blur layer composite pipeline directly from WGSL (bypassing DXBC), for
/// `regen_dxbc`.
pub(crate) fn compile_wgsl_now(
    device: &rune_gpu::Device,
    bind_layout: &rune_gpu::BindGroupLayout,
    format: rune_gpu::TextureFormat,
) {
    let mb_layout = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
        label: Some("motion blur bind layout"),
        entries: &bind_entries(),
    });
    let layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
        label: Some("motion blur layer composite"),
        bind_group_layouts: &[Some(bind_layout), Some(&mb_layout)],
        immediate_size: 0,
    });
    let wgsl = source();
    let shaders =
        crate::dxbc::Shaders::from_effect_wgsl(device, Some("motion blur layer composite"), &wgsl);
    let _ = shaders.create_render_pipeline(
        device,
        &crate::dxbc::RenderPipelineSpec {
            label: Some("motion blur layer composite"),
            layout: Some(&layout),
            vertex_entry: Some("vs"),
            vertex_buffers: &[Some(metallib::uber_vertex_layout())],
            primitive: metallib::uber_primitive(),
            fragment_entry: Some("fs"),
            fragment_constants: &[],
            targets: &[Some(rune_gpu::ColorTargetState {
                format,
                blend: Some(blend_mode_state(BlendMode::Normal)),
                write_mask: rune_gpu::ColorWrites::ALL,
            })],
            cache: None,
        },
    );
}

fn make_uniform_slab(
    device: &rune_gpu::Device,
    mb_layout: &rune_gpu::BindGroupLayout,
    stride: u32,
    capacity: usize,
) -> (rune_staging::OwnedBuffer, rune_gpu::BindGroup) {
    let bytes = u64::from(stride) * (capacity.max(1) as u64);
    let buffer = rune_staging::OwnedBuffer::from(device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("motion blur uniforms"),
        size: bytes,
        usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    }));
    let bind_group = device.create_bind_group(&rune_gpu::BindGroupDescriptor {
        label: Some("motion blur uniforms"),
        layout: mb_layout,
        entries: &[rune_gpu::BindGroupEntry {
            binding: 0,
            resource: rune_gpu::BindingResource::Buffer(rune_gpu::BufferBinding {
                buffer: &buffer,
                offset: 0,
                size: NonZeroU64::new(size_of::<MotionBlurUniforms>() as u64),
            }),
        }],
    });
    (buffer, bind_group)
}

impl MotionBlurPipelines {
    #[inline]
    pub fn uniform_bytes(&self) -> u64 {
        self.uniforms.size()
    }

    pub fn new(device: &rune_gpu::Device, bind_layout: &rune_gpu::BindGroupLayout) -> Self {
        Self::new_with_key(device, bind_layout, None)
    }

    pub fn new_with_key(
        device: &rune_gpu::Device,
        bind_layout: &rune_gpu::BindGroupLayout,
        uber_key: Option<cache::UberKey>,
    ) -> Self {
        rune_gpu::register_effects_metallib();
        let mb_layout = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
            label: Some("motion blur bind layout"),
            entries: &bind_entries(),
        });
        let layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
            label: Some("motion blur layer composite"),
            bind_group_layouts: &[Some(bind_layout), Some(&mb_layout)],
            immediate_size: 0,
        });
        let align = device.limits().min_uniform_buffer_offset_alignment.max(1);
        let stride = (size_of::<MotionBlurUniforms>() as u32).next_multiple_of(align);
        let capacity = INITIAL_CAPACITY;
        let (uniforms, bind_group) = make_uniform_slab(device, &mb_layout, stride, capacity);
        Self {
            uber_key,
            layout,
            mb_layout,
            shader: None,
            #[cfg(target_os = "windows")]
            shaders_precompiled: false,
            #[cfg(all(target_os = "windows", any(test, feature = "test-hooks")))]
            last_built_precompiled: false,
            entries: Vec::new(),
            stride,
            capacity,
            uniforms,
            bind_group,
        }
    }

    pub fn drop_shader_module(&mut self) {
        self.shader = None;
        #[cfg(target_os = "windows")]
        {
            self.shaders_precompiled = false;
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn has_shader_module(&self) -> bool {
        self.shader.is_some()
    }

    #[cfg(all(target_os = "windows", any(test, feature = "test-hooks")))]
    pub fn used_precompiled_dxbc(&self) -> bool {
        self.last_built_precompiled
    }

    fn ensure_shaders(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) {
        if self.shader.is_some() {
            return;
        }
        let wgsl = source();
        #[cfg(target_os = "windows")]
        let precompiled = if format != rune_gpu::TextureFormat::Rgba8Snorm
            && matches!(
                self.uber_key,
                Some(cache::UberKey::Windfoil { precompiled: true })
            ) {
            crate::dxbc::motion_blur(device, &wgsl)
        } else {
            None
        };
        #[cfg(not(target_os = "windows"))]
        let (precompiled, _, _) = (None::<crate::dxbc::Shaders>, format, self.uber_key);
        #[cfg(target_os = "windows")]
        {
            self.shaders_precompiled = precompiled.is_some();
        }
        #[allow(
            clippy::unnecessary_literal_unwrap,
            reason = "off Windows there is no precompiled bytecode, so the option is a literal None"
        )]
        let shaders = precompiled.unwrap_or_else(|| {
            crate::dxbc::Shaders::from_effect_wgsl(device, Some("motion blur layer composite"), &wgsl)
        });
        self.shader = Some(shaders);
    }

    pub fn ensure(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat, blend: BlendMode) {
        if self
            .entries
            .iter()
            .any(|(f, b, _)| *f == format && *b == blend)
        {
            return;
        }
        self.ensure_shaders(device, format);
        let pipeline_cache = cache::borrow_pipeline_cache(device);
        let make = |shaders: &crate::dxbc::Shaders| {
            shaders.create_render_pipeline(
                device,
                &crate::dxbc::RenderPipelineSpec {
                    label: Some("motion blur layer composite"),
                    layout: Some(&self.layout),
                    vertex_entry: Some("vs"),
                    vertex_buffers: &[Some(metallib::uber_vertex_layout())],
                    primitive: metallib::uber_primitive(),
                    fragment_entry: Some("fs"),
                    fragment_constants: &[],
                    targets: &[Some(rune_gpu::ColorTargetState {
                        format,
                        blend: Some(blend_mode_state(blend)),
                        write_mask: rune_gpu::ColorWrites::ALL,
                    })],
                    cache: pipeline_cache.as_deref(),
                },
            )
        };
        #[cfg(target_os = "windows")]
        if self.shaders_precompiled {
            let shaders = self.shader.as_ref().expect("motion blur shaders ensured");
            if let Some(pipeline) = crate::dxbc::checked(
                device,
                "motion blur layer composite",
                "compiling WGSL",
                || make(shaders),
            ) {
                #[cfg(any(test, feature = "test-hooks"))]
                {
                    self.last_built_precompiled = true;
                }
                cache::note_pipeline_compiled(device);
                self.entries.push((format, blend, pipeline));
                return;
            }
            let wgsl = source();
            self.shader = Some(crate::dxbc::Shaders::from_effect_wgsl(
                device,
                Some("motion blur layer composite"),
                &wgsl,
            ));
            self.shaders_precompiled = false;
        }
        #[cfg(all(target_os = "windows", any(test, feature = "test-hooks")))]
        {
            self.last_built_precompiled = false;
        }
        let pipeline = make(self.shader.as_ref().expect("motion blur shaders ensured"));
        cache::note_pipeline_compiled(device);
        self.entries.push((format, blend, pipeline));
    }

    pub fn ensure_for_format(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) {
        // At most `BlendMode::COUNT` distinct modes: dedup on the stack in first-seen order.
        let mut modes = [BlendMode::Normal; BlendMode::COUNT];
        let mut len = 1;
        for &(_, m, _) in &self.entries {
            if !modes[..len].contains(&m) {
                modes[len] = m;
                len += 1;
            }
        }
        for &mode in &modes[..len] {
            self.ensure(device, format, mode);
        }
    }

    #[inline]
    pub(crate) fn is_oversized(&self) -> bool {
        self.capacity > INITIAL_CAPACITY
    }

    fn replace_slab(&mut self, device: &rune_gpu::Device, new_cap: usize) {
        let (uniforms, bind_group) =
            make_uniform_slab(device, &self.mb_layout, self.stride, new_cap);
        self.uniforms = uniforms;
        self.bind_group = bind_group;
        self.capacity = new_cap;
    }

    pub(crate) fn shrink_to_initial(&mut self, device: &rune_gpu::Device) {
        if self.capacity > INITIAL_CAPACITY {
            self.replace_slab(device, INITIAL_CAPACITY);
        }
    }

    fn upload(
        &mut self,
        device: &rune_gpu::Device,
        staging: &rune_staging::Staging,
        blurs: &[LayerMotionBlurDraw],
        allow_shrink: bool,
    ) {
        if blurs.is_empty() {
            return;
        }
        let target = if blurs.len() > self.capacity {
            blurs.len().next_power_of_two().max(INITIAL_CAPACITY)
        } else if allow_shrink {
            crate::backdrop_blur::plan::shrink_uniform_slab_capacity(
                blurs.len(),
                self.capacity,
                INITIAL_CAPACITY,
            )
        } else {
            self.capacity
        };
        if target != self.capacity {
            self.replace_slab(device, target);
        }
        for (idx, draw) in blurs.iter().enumerate() {
            let u = MotionBlurUniforms::from_draw(draw);
            let offset = u64::from(self.stride) * (idx as u64);
            staging.write_buffer(&self.uniforms, offset, bytemuck::bytes_of(&u));
        }
    }

    #[inline]
    pub fn get(
        &self,
        format: rune_gpu::TextureFormat,
        blend: BlendMode,
    ) -> Option<&rune_gpu::RenderPipeline> {
        self.entries
            .iter()
            .find(|(f, b, _)| *f == format && *b == blend)
            .map(|(_, _, p)| p)
    }

    #[inline]
    pub fn dynamic_offset(&self, mb_idx: usize) -> u32 {
        (mb_idx as u32) * self.stride
    }
}

impl LayersMotionBlurGpuFxExt for crate::Renderer {
    /// Ensures the lazy motion-blur composite pipeline exists for every active target format when
    /// the current frame contains at least one visible motion-blurred layer.
    fn ensure_motion_blur_layer_pipelines(
        &mut self,
        device: &rune_gpu::Device,
        plus_lighter: bool,
    ) {
        // Runs every frame with an isolated layer: dedup the (at most `BlendMode::COUNT`) modes
        // on the stack in first-seen order instead of allocating a `Vec`.
        let mut modes = [BlendMode::Normal; BlendMode::COUNT];
        let mut len = 0;
        let mut has_mb = false;
        let Some(fx) = self.layers.fx.layers_ref() else {
            return;
        };
        for l in &fx.plan {
            if l.planned != Planned::Hidden && l.motion_blur.is_some() {
                has_mb = true;
                if !modes[..len].contains(&l.blend_mode) {
                    modes[len] = l.blend_mode;
                    len += 1;
                }
            }
        }
        if !has_mb {
            return;
        }
        if !modes[..len].contains(&BlendMode::Normal) {
            modes[len] = BlendMode::Normal;
            len += 1;
        }
        if plus_lighter && !modes[..len].contains(&BlendMode::PlusLighter) {
            modes[len] = BlendMode::PlusLighter;
            len += 1;
        }
        let layer_fmt = self.layer_format();
        let main_fmt = self.format;
        let cache = self.layers.fx.layers_or_init().motion_blur.get_or_insert_with(|| {
            MotionBlurPipelines::new_with_key(device, &self.bind_layout, Some(self.uber_key))
        });
        for &mode in &modes[..len] {
            cache.ensure(device, main_fmt, mode);
            cache.ensure(device, layer_fmt, mode);
            for fmt in self
                .layers
                .explicit_formats
                .iter()
                .copied()
                .chain(self.extra.iter().map(|&(f, _)| f))
            {
                cache.ensure(device, fmt, mode);
            }
        }
    }

    /// Uploads uniform blocks for this frame's pending motion-blur draws when the cache is active.
    fn upload_layer_motion_blurs(
        &mut self,
        device: &rune_gpu::Device,
        staging: &rune_staging::Staging,
    ) {
        if self.layers.fx.layers_ref().is_none_or(|fx| fx.motion_blur.is_none()) {
            return;
        }
        let in_flight = self.uploads.unsubmitted_flush.load(std::sync::atomic::Ordering::Acquire)
            || self.uploads.outstanding_encoders.load(std::sync::atomic::Ordering::Acquire) > 0;
        let can_shrink = !in_flight && !self.host_hooks.as_ref().is_some_and(|h| h.is_lost());
        let core = &mut self.layers;
        if let Some(fx) = core.fx.layers_mut()
            && let Some(cache) = fx.motion_blur.as_mut()
        {
            if fx.plan.iter().any(|l| l.motion_blur.is_some()) {
                cache.upload(device, staging, &core.pending_motion_blurs, can_shrink);
            } else if can_shrink {
                cache.shrink_to_initial(device);
            }
        }
    }

    /// Composites a motion-blurred isolated layer into `pass` using `MotionBlurPipelines`.
    fn draw_motion_blur_layer(
        &self,
        pass: &mut ActivePass<'_, '_>,
        format: rune_gpu::TextureFormat,
        blend: BlendMode,
        target: &Target,
        mb_idx: usize,
    ) {
        self.draw_motion_blur_pass(pass, format, blend, target, mb_idx);
    }

    fn draw_motion_blur_pass(
        &self,
        pass: &mut rune_gpu::RenderPass<'_>,
        format: rune_gpu::TextureFormat,
        blend: BlendMode,
        target: &Target,
        mb_idx: usize,
    ) {
        let Some(fx) = self.layers.fx.layers_ref() else {
            debug_assert!(false, "prepared motion blur layer composite cache");
            return;
        };
        let Some(cache) = fx.motion_blur.as_ref() else {
            debug_assert!(false, "prepared motion blur layer composite cache");
            return;
        };
        let Some(pipeline) = cache.get(format, blend) else {
            debug_assert!(false, "prepared motion blur layer composite pipeline");
            return;
        };
        let Some(quad) = fx.slabs.quad_slice(target.slab_slot.index()) else {
            return;
        };
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &target.composite, &[]);
        pass.set_bind_group(1, &cache.bind_group, &[cache.dynamic_offset(mb_idx)]);
        pass.set_vertex_buffer(0, quad);
        pass.draw(0..4, 0..1);
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait LayersMotionBlurGpuFxExt {
    fn ensure_motion_blur_layer_pipelines(&mut self, p0: &rune_gpu::Device, p1: bool);
    fn upload_layer_motion_blurs(&mut self, p0: &rune_gpu::Device, p1: &rune_staging::Staging);
    fn draw_motion_blur_layer(&self, p0: &mut ActivePass<'_, '_>, p1: rune_gpu::TextureFormat, p2: BlendMode, p3: &Target, p4: usize);
    fn draw_motion_blur_pass(&self, p0: &mut rune_gpu::RenderPass<'_>, p1: rune_gpu::TextureFormat, p2: BlendMode, p3: &Target, p4: usize);
}
