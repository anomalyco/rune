//! What Rune's pipelines other than the uber shader cost the first time a process makes them,
//! for rune-light's `shader_first_use` example and `builtin_shaders` test, which between them
//! build every pipeline Rune and its effect crates ship.

#[cfg(not(target_arch = "wasm32"))]
use super::csd_corners::CsdCorners;
use super::{
    Renderer,
    backdrop_blur::{BackdropBlur, filter::BackdropFilterGpu},
    damaged::retained::{Blit as DamageBlit, Clear as DamageClear, OffsetBlit as DamageOffsetBlit},
    draw::compact_glyph::pipeline as compact_glyph,
    layer_blur,
    layers::{
        affine::AffinePipelines,
        blur_atlas::BlurAtlasPipelines,
        cutout::InlineCutoutPipelines,
        drop_shadow::{ALPHA_BLUR_WGSL, composite_source as drop_shadow_composite_source},
        mask::MaskPipelines,
        motion_blur::source as motion_blur_source,
        scroll_fade_blur::ScrollFadeBlurPipelines,
    },
    metallib,
    pass::blit::BackdropBlit,
    surface_alpha::AlphaSurface,
    variant,
};

fn build_drop_shadow_blur(device: &wgpu::Device) {
    let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("drop shadow blur bind layout"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: None,
                },
                count: None,
            },
        ],
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("drop shadow blur"),
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });
    let shader = super::dxbc::TrackedShader::from_wgsl(device, Some("drop shadow alpha blur"), ALPHA_BLUR_WGSL);
    drop(shader.create_render_pipeline(
        device,
        &super::dxbc::RenderPipelineSpec {
            label: Some("drop shadow alpha blur"),
            layout: Some(&layout),
            vertex_entry: Some("vs"),
            vertex_buffers: &[],
            primitive: wgpu::PrimitiveState::default(),
            fragment_entry: Some("fs"),
            fragment_constants: &[],
            targets: &[Some(wgpu::ColorTargetState {
                format: wgpu::TextureFormat::R8Unorm,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
            cache: None,
        },
    ));
}

fn build_drop_shadow_composite(
    device: &wgpu::Device,
    base_bind_layout: &wgpu::BindGroupLayout,
    format: wgpu::TextureFormat,
) {
    let tex_entry = |binding: u32| wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    };
    let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("drop shadow composite bind layout"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: None,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            tex_entry(2),
            tex_entry(3),
            tex_entry(4),
            tex_entry(5),
        ],
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("drop shadow composite"),
        bind_group_layouts: &[Some(base_bind_layout), Some(&bgl)],
        immediate_size: 0,
    });
    let wgsl = drop_shadow_composite_source();
    let shader = super::dxbc::TrackedShader::from_wgsl(device, Some("drop shadow composite"), &wgsl);
    drop(shader.create_render_pipeline(
        device,
        &super::dxbc::RenderPipelineSpec {
            label: Some("drop shadow composite"),
            layout: Some(&layout),
            vertex_entry: Some("vs"),
            vertex_buffers: &[Some(metallib::uber_vertex_layout())],
            primitive: metallib::uber_primitive(),
            fragment_entry: Some("fs"),
            fragment_constants: &[],
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: Some(super::blend_state(super::Blend::SourceOver)),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            cache: None,
        },
    ));
}

fn build_motion_blur(
    device: &wgpu::Device,
    base_bind_layout: &wgpu::BindGroupLayout,
    format: wgpu::TextureFormat,
) {
    let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("motion blur bind layout"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: true,
                min_binding_size: None,
            },
            count: None,
        }],
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("motion blur layer composite"),
        bind_group_layouts: &[Some(base_bind_layout), Some(&bgl)],
        immediate_size: 0,
    });
    let wgsl = motion_blur_source();
    let shader = super::dxbc::TrackedShader::from_wgsl(device, Some("motion blur layer composite"), &wgsl);
    drop(shader.create_render_pipeline(
        device,
        &super::dxbc::RenderPipelineSpec {
            label: Some("motion blur layer composite"),
            layout: Some(&layout),
            vertex_entry: Some("vs"),
            vertex_buffers: &[Some(metallib::uber_vertex_layout())],
            primitive: metallib::uber_primitive(),
            fragment_entry: Some("fs"),
            fragment_constants: &[],
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: Some(super::blend_state(super::Blend::SourceOver)),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            cache: None,
        },
    ));
}

fn build_mipmap_downsample(device: &wgpu::Device) {
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("mipmap builtin warmup"),
        size: wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 2,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        // sRGB always selects `Strategy::RenderPass` on Metal so `DOWNSAMPLE_WGSL` compiles.
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: rune_gpu::mipmap::RENDER_DOWNSAMPLE_USAGES,
        view_formats: &[],
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("mipmap builtin warmup"),
    });
    let mut generator = rune_gpu::mipmap::MipmapGenerator::new(device);
    generator.generate(&mut encoder, &tex).ok();
}

impl Renderer {
    /// Makes and drops a backdrop blur with its composite for this renderer's format, for regen_dxbc.
    #[doc(hidden)]
    pub fn make_backdrop_blur(&self, device: &wgpu::Device) {
        BackdropBlur::new(device, &self.bind_layout, self.uber_key, self.layer_format())
            .ensure_composite(device, self.format);
    }

    /// Makes and drops the batched blur-atlas pass and composite pipelines from WGSL, for
    /// `regen_dxbc` and `builtin_shaders`.
    #[doc(hidden)]
    pub fn make_blur_atlas(&self, device: &wgpu::Device) {
        let mut p = BlurAtlasPipelines::new(device, &self.bind_layout);
        p.ensure_blur(device, self.layer_format());
        p.ensure_for_format(device, self.format);
        p.ensure_for_format(device, self.layer_format());
    }

    /// Makes and drops the 24 B compact gray-glyph pipeline from WGSL against this renderer's
    /// group 0 bind layout, for `regen_dxbc`.
    #[doc(hidden)]
    pub fn make_compact_glyph(&self, device: &wgpu::Device) {
        drop(compact_glyph::compile_wgsl_now(device, &self.bind_layout, self.format));
    }

    /// Makes and drops the write-only flat opaque `Kind::Rect` pipeline from WGSL against this
    /// renderer's uber pipeline layout, for `regen_dxbc`.
    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    pub fn make_rect_opaque(&self, device: &wgpu::Device) {
        let shader = super::dxbc::Shaders::from_wgsl(device, Some("rect opaque"), super::uber_wgsl::RECT_OPAQUE);
        drop(Self::pipeline_with_blend(device, &self.layout, &shader, self.format, "vs", "uber pinned rect opaque", None));
    }

    /// Makes and drops the fast solid/circular-rounded `Kind::Rect` pipeline from WGSL against
    /// this renderer's uber pipeline layout, for `regen_dxbc`.
    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    pub fn make_rect_fast(&self, device: &wgpu::Device) {
        let shader = super::dxbc::Shaders::from_wgsl(device, Some("rect fast"), super::uber_wgsl::RECT_FAST);
        drop(Self::pipeline_with(
            device,
            &self.layout,
            &shader,
            self.format,
            "vs",
            "uber pinned rect fast",
            super::blend_state(super::Blend::SourceOver),
        ));
    }

    /// Makes and drops the 24 B compact dual-source LCD-glyph pipeline from WGSL against this
    /// renderer's group 0 bind layout, for `regen_dxbc`.
    #[doc(hidden)]
    pub fn make_compact_glyph_lcd(&self, device: &wgpu::Device) {
        drop(compact_glyph::compile_lcd_wgsl_now(device, &self.bind_layout, self.format));
    }

    /// Makes and drops the outline-free wide dual-source LCD atlas pipeline from WGSL against
    /// this renderer's uber pipeline layout, for `regen_dxbc`.
    #[doc(hidden)]
    pub fn make_glyph_lcd_atlas(&self, device: &wgpu::Device) {
        drop(variant::lcd::compile_lcd_atlas_wgsl_now(device, &self.layout, self.format));
    }

    /// Builds every built-in pipeline whose layout depends on this renderer's group 0 bind layout
    /// (`Classic` 6-binding vs `Windfoil` 7-binding).
    fn build_layout_builtins(&self, device: &wgpu::Device) {
        self.make_backdrop_blur(device);
        let mut filter = BackdropFilterGpu::new(device, &self.bind_layout, self.uber_key);
        filter.ensure_composite(device, self.format);
        self.make_blur_atlas(device);
        self.make_compact_glyph(device);
        drop(compact_glyph::compile_unfaded_wgsl_now(device, &self.bind_layout, self.format));
        drop(compact_glyph::compile_lcd_gray_wgsl_now(device, &self.bind_layout, self.format));
        if device.features().contains(wgpu::Features::DUAL_SOURCE_BLENDING) {
            self.make_compact_glyph_lcd(device);
            drop(compact_glyph::compile_lcd_unfaded_wgsl_now(device, &self.bind_layout, self.format));
            self.make_glyph_lcd_atlas(device);
        }
        build_drop_shadow_composite(device, &self.bind_layout, self.format);
        let mut sfb = ScrollFadeBlurPipelines::new(device, &self.bind_layout, self.uber_key);
        sfb.ensure_pass1(device, self.layer_format());
        sfb.ensure_for_format(device, self.format);
        let mut mask = MaskPipelines::new(device, &self.bind_layout, self.uber_key);
        mask.ensure_for_format(device, self.format);
        let mut affine = AffinePipelines::new(device, &self.bind_layout, self.uber_key);
        affine.ensure_for_format(device, self.format);
        let mut cutout = InlineCutoutPipelines::new(device, &self.bind_layout, self.uber_key);
        cutout.ensure_for_format(device, self.format);
        build_motion_blur(device, &self.bind_layout, self.format);
    }

    /// Makes, times and drops every built-in pass Rune ships, in milliseconds each.
    #[doc(hidden)]
    pub fn first_use_ms(&self, device: &wgpu::Device) -> Vec<(&'static str, f64)> {
        fn ms(f: impl FnOnce()) -> f64 {
            let start = rune_core::time::now();
            f();
            start.elapsed().as_secs_f64() * 1e3
        }
        let mut out = vec![
            ("backdrop_blur", ms(|| self.make_backdrop_blur(device))),
            ("backdrop_filter", ms(|| {
                let mut f = BackdropFilterGpu::new(device, &self.bind_layout, self.uber_key);
                f.ensure_composite(device, self.format);
            })),
            ("layer_blur", ms(|| drop(layer_blur::Pipeline::new(device, self.layer_format())))),
            ("blur_atlas", ms(|| self.make_blur_atlas(device))),
            ("compact_glyph", ms(|| {
                self.make_compact_glyph(device);
                drop(compact_glyph::compile_unfaded_wgsl_now(device, &self.bind_layout, self.format));
                drop(compact_glyph::compile_lcd_gray_wgsl_now(device, &self.bind_layout, self.format));
                if device.features().contains(wgpu::Features::DUAL_SOURCE_BLENDING) {
                    self.make_compact_glyph_lcd(device);
                    drop(compact_glyph::compile_lcd_unfaded_wgsl_now(device, &self.bind_layout, self.format));
                    self.make_glyph_lcd_atlas(device);
                }
            })),
            ("damage_and_blit", ms(|| {
                drop(DamageBlit::new(device, self.format));
                drop(DamageOffsetBlit::new(device, self.format));
                drop(DamageClear::new(device, self.format));
                drop(BackdropBlit::new(device, self.format));
                #[cfg(not(target_arch = "wasm32"))]
                drop(CsdCorners::new(device, self.format));
            })),
            ("layer_effects", ms(|| {
                build_drop_shadow_blur(device);
                build_drop_shadow_composite(device, &self.bind_layout, self.format);
                let mut sfb = ScrollFadeBlurPipelines::new(device, &self.bind_layout, self.uber_key);
                sfb.ensure_pass1(device, self.layer_format());
                sfb.ensure_for_format(device, self.format);
                let mut mask = MaskPipelines::new(device, &self.bind_layout, self.uber_key);
                mask.ensure_for_format(device, self.format);
                let mut affine = AffinePipelines::new(device, &self.bind_layout, self.uber_key);
                affine.ensure_for_format(device, self.format);
                let mut cutout = InlineCutoutPipelines::new(device, &self.bind_layout, self.uber_key);
                cutout.ensure_for_format(device, self.format);
                build_motion_blur(device, &self.bind_layout, self.format);
            })),
            ("mipmap", ms(|| build_mipmap_downsample(device))),
        ];
        #[cfg(feature = "media")]
        out.push(("video", ms(|| drop(rune_media::native_surface::SurfaceRenderer::new(device, self.format)))));
        out.push(("alpha", ms(|| drop(AlphaSurface::new(device, self.format, (16, 16))))));
        // Also warm Windfoil (7-binding group 0, `FillPass`, and subpixel `dual_wgsl`) when this
        // renderer started Classic (macOS default), or warm `FillPass` + `dual_wgsl` directly on
        // Windfoil renderers, so both layouts are precompiled into `builtin_native*.metallib`.
        out.push(("windfoil_builtins", ms(|| {
            if let Ok(mut windfoil) = Renderer::try_create(device, self.format, false) {
                windfoil.ensure_fill_pass(device);
                if device.features().contains(wgpu::Features::DUAL_SOURCE_BLENDING) {
                    windfoil.compile_subpixel_now(device).ok();
                }
                if matches!(self.uber, variant::Uber::Classic) {
                    windfoil.build_layout_builtins(device);
                }
            }
        })));
        out
    }
}

/// Makes and drops the straight-alpha pass from its WGSL, for regen_dxbc to take the HLSL wgpu
/// generates for it.
#[doc(hidden)]
pub fn make_straight_alpha(device: &wgpu::Device, format: wgpu::TextureFormat) {
    drop(AlphaSurface::new(device, format, (16, 16)));
}

/// Makes and drops the layer blur's pipelines from their WGSL, for regen_dxbc.
#[doc(hidden)]
pub fn make_layer_blur(device: &wgpu::Device) {
    drop(layer_blur::Pipeline::new(device, wgpu::TextureFormat::Rgba8Unorm));
}

/// First 32 hex chars of the BLAKE3 of `wgsl` with `\r\n` normalised to `\n`, matching
/// `crates/rune-gpu/src/metal/builtin_table.rs` (`SOURCES`).
#[doc(hidden)]
pub fn builtin_wgsl_hash(wgsl: &str) -> String {
    // Borrow LF-only sources (the common case) instead of copying them through `replace`.
    let lf: std::borrow::Cow<'_, str> =
        if wgsl.contains("\r\n") { wgsl.replace("\r\n", "\n").into() } else { wgsl.into() };
    blake3::hash(lf.as_bytes()).to_hex()[..32].to_owned()
}

/// How many pipelines Rune's Metal backend compiled at runtime because its precompiled library
/// lacked them; `None` on any other backend.
#[doc(hidden)]
pub fn precompiled_misses(device: &wgpu::Device) -> Option<usize> {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    if rune_gpu::metal::raw_device(device).is_some() {
        return Some(rune_gpu::metal::builtin_misses());
    }
    let _ = device;
    None
}