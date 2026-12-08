//! In-window backdrop blur (`El::backdrop_blur`, `KIND_BACKDROP_BLUR` records). At each record
//! the pass splits (`ActivePass::split`) and copies what is below into the pooled backdrop, a
//! dual-filter pyramid blurs it at half resolution inside the record's rect plus the blur's reach,
//! and a composite quad draws the result inside the record's rounded rect and clip. The pyramid
//! covers only that region, not the window, grows to fit, shrinks past 4× area hysteresis, and
//! releases after idle frames. Built on the
//! first record; frames without one never touch it.
use bytemuck::{Pod, Zeroable};

use super::*;

/// Initial uniform-slot capacity for backdrop blurs in a frame. Frames with more blurred
/// elements grow the buffer so every blurred element blurs, matching CSS `backdrop-filter`.
pub const MAX_BACKDROP_BLURS: usize = 4;

/// Pyramid levels below the backdrop, the first at half resolution.
pub(in crate::render) const MIPS: u32 = 7;
/// Uniform slot stride: the largest `min_uniform_buffer_offset_alignment` WebGPU allows.
const SLOT: u64 = 256;
/// Uniform slots per record: one per level for passes that read the pyramid, then the first
/// down pass, which reads the backdrop.
const SLOTS: usize = MIPS as usize + 1;
/// Pyramid sizes are multiples of this many half-resolution texels, so every level halves
/// exactly and small changes in a region's size don't reallocate.
pub(in crate::render) const STEP: u32 = 1 << (MIPS - 1);
/// Standard deviation in device pixels of the pyramid's blur when its up chain starts at level
/// `n` at full weight (`n = 0`: the half-resolution downsample alone). Measured from the
/// filters' line spread; each level doubles it, and a crossfade mixes variances linearly.
pub(in crate::render) const SIGMAS: [f32; MIPS as usize] = [1.58, 4.53, 9.62, 19.51, 39.15, 78.36, 156.2];

/// Computes the next uniform-slot capacity for `count` blur records without exceeding
/// `max_buffer_size` or the `u32` dynamic-offset range.
pub(super) fn target_capacity(current: usize, count: usize, max_buffer_size: u64) -> usize {
    if count <= current { return current; }
    let stride = SLOTS as u64 * SLOT;
    let max_cap = (max_buffer_size.min(u32::MAX as u64) / stride) as usize;
    count
        .checked_next_power_of_two()
        .unwrap_or(usize::MAX)
        .max(MAX_BACKDROP_BLURS)
        .min(max_cap)
        .max(current)
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct Level {
    /// x: share of the coarser level in an up pass.
    pub(super) w: [f32; 4],
    /// The region's bounds in the source's uv, clamping every tap.
    pub(super) region: [f32; 4],
    /// Source uv from target uv: `uv * xy + zw`.
    pub(super) map: [f32; 4],
    /// Where the pyramid sits, in window device pixels: origin xy, extent zw. Level 0 of each
    /// slot carries it for the composite.
    pub(super) place: [f32; 4],
}

const _: () = {
    assert!(std::mem::size_of::<Level>() == 64);
    assert!(std::mem::offset_of!(Level, w) == 0);
    assert!(std::mem::offset_of!(Level, region) == 16);
    assert!(std::mem::offset_of!(Level, map) == 32);
    assert!(std::mem::offset_of!(Level, place) == 48);
};

/// Planned pyramid geometry for one `KIND_BACKDROP_BLUR` record, shared with `cpu_boot::backdrop`.
#[derive(Clone, Copy, Debug)]
pub(in crate::render) struct Plan {
    /// The up chain starts at this level (at least 1), mixing `share` of it with the finer level.
    pub levels: usize,
    pub share: f32,
    /// Window device pixels blurred: the rect plus the blur's reach, inside the viewport.
    pub region: [f32; 4],
    /// The pyramid's window origin, aligned to a texel of level `levels`.
    pub origin: [f32; 2],
    /// Minimum level-0 pyramid size in half-resolution texels (a positive multiple of `STEP`).
    pub size: [u32; 2],
}

/// Plans one backdrop blur record's region, aligned origin, start level and minimum pyramid size,
/// or returns `None` when its region is empty.
pub(in crate::render) fn plan_region(i: &Instance, viewport: (u32, u32)) -> Option<Plan> {
    let sigma = i.params[0];
    let (n, share) = levels(sigma, MIPS as usize - 1);
    let reach = sigma.min(SIGMAS[n]) * 3.0 + 2.0;
    let v = [viewport.0 as f32, viewport.1 as f32];
    let region = [
        (i.rect[0] - reach).max(0.0),
        (i.rect[1] - reach).max(0.0),
        (i.rect[0] + i.rect[2] + reach).min(v[0]),
        (i.rect[1] + i.rect[3] + reach).min(v[1]),
    ];
    if region[2] <= region[0] || region[3] <= region[1] { return None; }
    // On level n's texel grid, so the blur stays put while content scrolls under it.
    let align = (2u32 << n) as f32;
    let origin = [(region[0] / align).floor() * align, (region[1] / align).floor() * align];
    let size = [0, 1].map(|k| ((((region[k + 2] - origin[k]) / 2.0).ceil() as u32).next_multiple_of(STEP)).max(STEP));
    Some(Plan { levels: n, share, region, origin, size })
}

/// Inclusive-start, exclusive-end texel bounds `(x0, y0, x1, y1)` of pyramid level `m` covering
/// `region` plus two texels on each side (the reach of its taps into the next level), clamped to
/// the level's dimensions.
pub(in crate::render) fn level_scissor(region: [f32; 4], origin: [f32; 2], pyramid: [u32; 2], m: usize) -> (u32, u32, u32, u32) {
    let k = (2u32 << m) as f32;
    let (w, h) = ((pyramid[0] >> m).max(1), (pyramid[1] >> m).max(1));
    let x = (((region[0] - origin[0]) / k).floor() as u32).saturating_sub(2).min(w - 1);
    let y = (((region[1] - origin[1]) / k).floor() as u32).saturating_sub(2).min(h - 1);
    let r = (((region[2] - origin[0]) / k).ceil() as u32 + 2).min(w);
    let b = (((region[3] - origin[1]) / k).ceil() as u32 + 2).min(h);
    (x, y, r.max(x + 1), b.max(y + 1))
}

/// One record's pyramid run, prepared with its uniforms.
#[derive(Clone, Copy)]
struct Record {
    at: u32,
    slot: usize,
    /// The up chain starts at this level (at least 1).
    levels: usize,
    /// Window device pixels blurred: the rect plus the blur's reach, inside the viewport.
    region: [f32; 4],
    /// The pyramid's window origin, aligned to a texel of level `levels`.
    origin: [f32; 2],
}

struct Pyramid {
    /// Level 0 in texels; level m is `size >> m`.
    size: [u32; 2],
    down: Vec<wgpu::TextureView>,
    up: Vec<wgpu::TextureView>,
    /// The down pass into level m + 1 reads level m.
    down_binds: Vec<wgpu::BindGroup>,
    /// The up pass into level m reads down level m + 1 (where the chain starts) or up level m + 1.
    up_binds: Vec<(wgpu::BindGroup, Option<wgpu::BindGroup>)>,
    /// Up level 0, what the composite samples.
    result: wgpu::BindGroup,
    /// 1x1 opaque white texture bound with `result_layout` so the composite shader emits
    /// `vec4(cov)` when attenuating translucent destinations before adding the blurred sample.
    mask: wgpu::BindGroup,
}

/// Scales destination RGBA by `1 - src.a` (`1 - cov` when sampling the 1x1 white mask).
const ERASE_BLEND: wgpu::BlendState = wgpu::BlendState {
    color: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::Zero,
        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
        operation: wgpu::BlendOperation::Add,
    },
    alpha: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::Zero,
        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
        operation: wgpu::BlendOperation::Add,
    },
};

/// Adds premultiplied `col * cov` onto a destination already scaled by `1 - cov`.
const ADD_BLEND: wgpu::BlendState = wgpu::BlendState {
    color: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::One,
        dst_factor: wgpu::BlendFactor::One,
        operation: wgpu::BlendOperation::Add,
    },
    alpha: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::One,
        dst_factor: wgpu::BlendFactor::One,
        operation: wgpu::BlendOperation::Add,
    },
};

/// The down and up passes' shader (`backdrop_blur.wgsl`).
pub(crate) const BLUR_WGSL: &str = super::uber_wgsl::BACKDROP_BLUR;

/// The composite's shader: the clip helpers, then `backdrop_composite.wgsl`.
pub(crate) fn composite_wgsl() -> String { format!("{CLIP_WGSL}\n{}", super::uber_wgsl::BACKDROP_COMPOSITE) }

fn composite_from_wgsl(device: &wgpu::Device, wgsl: &str) -> super::dxbc::Shaders {
    super::dxbc::Shaders::one(device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("backdrop blur composite"), source: wgpu::ShaderSource::Wgsl(wgsl.into()) }))
}

/// Pre-compiled pipelines, layouts, shaders and sampler for [`BackdropBlur`], built off-thread
/// without allocating any GPU textures, buffers or bind groups until the first blurred frame.
pub(super) struct WarmedBackdropBlur {
    uber_key: super::pipelines::cache::UberKey,
    down: wgpu::RenderPipeline,
    up: wgpu::RenderPipeline,
    level_layout: wgpu::BindGroupLayout,
    result_layout: wgpu::BindGroupLayout,
    composite_layout: wgpu::PipelineLayout,
    /// The composite's stages: precompiled (`composite_precompiled`) or from WGSL.
    composite: super::dxbc::Shaders,
    composite_precompiled: bool,
    composites: Vec<(wgpu::TextureFormat, super::pipelines::cache::BackdropCompositePipelines)>,
    sampler: wgpu::Sampler,
}

impl WarmedBackdropBlur {
    pub(super) fn new(
        device: &wgpu::Device,
        uber: &wgpu::BindGroupLayout,
        uber_key: super::pipelines::cache::UberKey,
    ) -> Self {
        use super::pipelines::cache;
        let device_cache = cache::for_device(device);
        let precompiled_flag = cache::pass_precompiled();
        let base = device_cache
            .as_ref()
            .and_then(|c| c.get_backdrop_blur_base(precompiled_flag))
            .unwrap_or_else(|| {
                let texture = |binding| wgpu::BindGroupLayoutEntry {
                    binding,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                };
                let sampler_entry = |binding| wgpu::BindGroupLayoutEntry {
                    binding,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                };
                let levels_entry = |binding, visibility| wgpu::BindGroupLayoutEntry {
                    binding,
                    visibility,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: wgpu::BufferSize::new(std::mem::size_of::<Level>() as u64),
                    },
                    count: None,
                };
                let level_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some("backdrop blur level"),
                    entries: &[texture(0), texture(1), sampler_entry(2), levels_entry(3, wgpu::ShaderStages::FRAGMENT)],
                });
                let result_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some("backdrop blur result"),
                    entries: &[texture(0), sampler_entry(1), levels_entry(2, wgpu::ShaderStages::FRAGMENT)],
                });
                let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("backdrop blur"),
                    bind_group_layouts: &[Some(&level_layout)],
                    immediate_size: 0,
                });
                let pass = |vertex: &wgpu::ShaderModule, fragment: &wgpu::ShaderModule, entry: &str| {
                    super::pipelines::fullscreen::fullscreen_pipeline(
                        device,
                        super::pipelines::fullscreen::FullscreenPipeline::new(
                            "backdrop blur", &layout, vertex, fragment, layers::FORMAT,
                        ).fragment_entry(entry),
                    )
                };
                // DX12 takes the bytecode regen_dxbc compiled from this WGSL; elsewhere, or when it's stale or
                // refused, the WGSL compiles here.
                #[cfg(target_os = "windows")]
                let precompiled = super::dxbc::backdrop_blur(device, BLUR_WGSL, |m| (pass(&m[0], &m[1], "fs_down"), pass(&m[0], &m[2], "fs_up")));
                #[cfg(not(target_os = "windows"))]
                let precompiled = None;
                #[allow(clippy::unnecessary_literal_unwrap, reason = "off Windows there is no precompiled bytecode, so the option is a literal None")]
                let (down, up) = precompiled.unwrap_or_else(|| {
                    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("backdrop blur"), source: wgpu::ShaderSource::Wgsl(BLUR_WGSL.into()) });
                    (pass(&shader, &shader, "fs_down"), pass(&shader, &shader, "fs_up"))
                });
                let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
                    label: Some("backdrop blur"),
                    mag_filter: wgpu::FilterMode::Linear,
                    min_filter: wgpu::FilterMode::Linear,
                    ..Default::default()
                });
                let base = cache::BackdropBlurBase { down, up, level_layout, result_layout, sampler };
                if let Some(c) = &device_cache {
                    c.put_backdrop_blur_base(precompiled_flag, base.clone());
                }
                base
            });
        let comp_base = device_cache
            .as_ref()
            .and_then(|c| c.get_backdrop_composite_base(uber_key, precompiled_flag))
            .unwrap_or_else(|| {
                let composite_wgsl = composite_wgsl();
                #[cfg(target_os = "windows")]
                let composite = super::dxbc::backdrop_composite(device, &composite_wgsl);
                #[cfg(not(target_os = "windows"))]
                let composite = None;
                let composite_precompiled = composite.is_some();
                #[allow(clippy::unnecessary_literal_unwrap, reason = "off Windows there is no precompiled bytecode, so the option is a literal None")]
                let composite = composite.unwrap_or_else(|| composite_from_wgsl(device, &composite_wgsl));
                let composite_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("backdrop blur composite"),
                    bind_group_layouts: &[Some(uber), Some(&base.result_layout)],
                    immediate_size: 0,
                });
                let comp_base = cache::BackdropCompositeBase {
                    composite_layout,
                    composite,
                    composite_precompiled,
                };
                if let Some(c) = &device_cache {
                    c.put_backdrop_composite_base(uber_key, precompiled_flag, comp_base.clone());
                }
                comp_base
            });
        Self {
            uber_key,
            down: base.down,
            up: base.up,
            level_layout: base.level_layout,
            result_layout: base.result_layout,
            composite_layout: comp_base.composite_layout,
            composite: comp_base.composite,
            composite_precompiled: comp_base.composite_precompiled,
            composites: Vec::new(),
            sampler: base.sampler,
        }
    }

    pub(super) fn ensure_composite(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        if self.composites.iter().any(|(f, _)| *f == format) { return; }
        let device_cache = super::pipelines::cache::for_device(device);
        let precompiled_flag = super::pipelines::cache::pass_precompiled();
        if let Some(cached) = device_cache
            .as_ref()
            .and_then(|c| c.get_backdrop_composite_pipeline(self.uber_key, format, precompiled_flag))
        {
            self.composites.push((format, cached));
            return;
        }
        let composite_layout = &self.composite_layout;
        let make_one = |shaders: &super::dxbc::Shaders, label: &'static str, blend: wgpu::BlendState| {
            super::pipelines::fullscreen::fullscreen_pipeline(
                device,
                super::pipelines::fullscreen::FullscreenPipeline::new(
                    label, composite_layout, &shaders.vertex, &shaders.fragment, format,
                )
                .uber(&[Some(metallib::uber_vertex_layout())], metallib::uber_primitive())
                .blend(blend),
            )
        };
        let make = |shaders: &super::dxbc::Shaders| super::pipelines::cache::BackdropCompositePipelines {
            source_over: make_one(shaders, "backdrop blur composite", super::blend_state(Blend::SourceOver)),
            erase: make_one(shaders, "backdrop blur composite erase", ERASE_BLEND),
            add: make_one(shaders, "backdrop blur composite add", ADD_BLEND),
        };
        #[cfg(target_os = "windows")]
        if self.composite_precompiled {
            if let Some(pipelines) = super::dxbc::checked(device, "backdrop blur composite", "compiling WGSL", || make(&self.composite)) {
                if let Some(c) = &device_cache {
                    c.put_backdrop_composite_pipeline(self.uber_key, format, precompiled_flag, pipelines.clone());
                }
                self.composites.push((format, pipelines));
                return;
            }
            self.composite = composite_from_wgsl(device, &composite_wgsl());
            self.composite_precompiled = false;
        }
        #[cfg(not(target_os = "windows"))]
        let _ = self.composite_precompiled;
        let pipelines = make(&self.composite);
        if let Some(c) = &device_cache {
            c.put_backdrop_composite_pipeline(self.uber_key, format, precompiled_flag, pipelines.clone());
        }
        self.composites.push((format, pipelines));
    }
}

type PlacedBlur = (u32, usize, f32, [f32; 4], [f32; 2]);

pub(super) struct BackdropBlur {
    warmed: WarmedBackdropBlur,
    dummy: wgpu::TextureView,
    white: wgpu::Texture,
    white_view: wgpu::TextureView,
    white_uploaded: bool,
    uniforms: wgpu::Buffer,
    capacity: usize,
    pyramid: Option<Pyramid>,
    /// Releases `pyramid` after `BACKDROP_IDLE_FRAMES` consecutive prepared frames with no blur.
    pyramid_retention: pass::BackdropRetention,
    /// The down pass into level 0, reading the pooled backdrop of each format.
    first: Vec<(wgpu::TextureFormat, wgpu::BindGroup)>,
    records: Vec<Record>,
    placed: Vec<PlacedBlur>,
    levels: Vec<u8>,
}

/// Picks the level-0 pyramid dimensions (in half-resolution texels, multiples of `STEP`) for a
/// frame needing `need` inside window cap `cap`. Keeps `have` (growing axes as needed up to `cap`)
/// while its area is at most four times `need`'s area, and shrinks directly to `need` once a large
/// transient blur (such as a full-window dropzone) closes and leaves only a small control.
pub(super) fn pyramid_target_size(have: Option<[u32; 2]>, need: [u32; 2], cap: [u32; 2]) -> [u32; 2] {
    let need = [need[0].max(STEP), need[1].max(STEP)];
    let area = |s: [u32; 2]| u64::from(s[0]) * u64::from(s[1]);
    let limit = area(need).saturating_mul(4);
    match have {
        Some(h) if area(h) <= limit => {
            let grown = [0, 1].map(|k| h[k].min(cap[k]).max(need[k]));
            if area(grown) <= limit { grown } else { need }
        }
        _ => need,
    }
}

/// The up chain's start level `n` (1..=top) and the share of level `n` that gives `sigma`.
pub(in crate::render) fn levels(sigma: f32, top: usize) -> (usize, f32) {
    let top = top.clamp(1, SIGMAS.len() - 1);
    let sigma = sigma.clamp(SIGMAS[0], SIGMAS[top]);
    let n = (1..=top).find(|&n| sigma <= SIGMAS[n]).unwrap_or(top);
    let (a, b) = (SIGMAS[n - 1], SIGMAS[n]);
    (n, ((sigma * sigma - a * a) / (b * b - a * a)).clamp(0.0, 1.0))
}

impl BackdropBlur {
    pub(super) fn from_warmed(device: &wgpu::Device, warmed: WarmedBackdropBlur) -> Self {
        let dummy = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("backdrop blur stand-in"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: layers::FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        }).create_view(&Default::default());
        let white = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("backdrop blur mask white"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let white_view = white.create_view(&Default::default());
        let capacity = MAX_BACKDROP_BLURS;
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("backdrop blur levels"),
            size: (capacity * SLOTS) as u64 * SLOT,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        BackdropBlur {
            warmed, dummy, white, white_view, white_uploaded: false, uniforms, capacity, pyramid: None, pyramid_retention: pass::BackdropRetention::Active, first: Vec::new(), records: Vec::new(), placed: Vec::new(), levels: Vec::new(),
        }
    }

    pub(super) fn new(
        device: &wgpu::Device,
        uber: &wgpu::BindGroupLayout,
        uber_key: super::pipelines::cache::UberKey,
    ) -> Self {
        Self::from_warmed(device, WarmedBackdropBlur::new(device, uber, uber_key))
    }

    fn levels_binding(&self) -> wgpu::BindingResource<'_> {
        wgpu::BindingResource::Buffer(wgpu::BufferBinding {
            buffer: &self.uniforms,
            offset: 0,
            size: wgpu::BufferSize::new(std::mem::size_of::<Level>() as u64),
        })
    }

    fn level_bind(&self, device: &wgpu::Device, src: &wgpu::TextureView, fine: &wgpu::TextureView) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("backdrop blur level"),
            layout: &self.warmed.level_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(src) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(fine) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.warmed.sampler) },
                wgpu::BindGroupEntry { binding: 3, resource: self.levels_binding() },
            ],
        })
    }

    /// Drops the blur pyramid and its per-frame scratch buffers while leaving live backdrop source
    /// bindings intact.
    pub(super) fn drop_pyramid(&mut self) {
        self.pyramid = None;
        self.pyramid_retention = pass::BackdropRetention::Active;
        self.placed = Vec::new();
        self.levels = Vec::new();
    }

    /// Drops the cached source bind group for `format` when its pooled backdrop texture is freed,
    /// so `wgpu` does not keep the dropped texture alive through `first`.
    pub(super) fn unbind_backdrop(&mut self, format: wgpu::TextureFormat) {
        self.first.retain(|(f, _)| *f != format);
    }

    #[cfg(test)]
    pub(super) fn has_backdrop_binding(&self, format: wgpu::TextureFormat) -> bool {
        self.first.iter().any(|(f, _)| *f == format)
    }

    #[cfg(test)]
    pub(super) fn pyramid_size(&self) -> Option<[u32; 2]> {
        self.pyramid.as_ref().map(|p| p.size)
    }

    /// Drops the pyramid and the bindings of the pooled backdrops, which `Renderer::give_back`
    /// drops; the next blurred frame makes them again.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn give_back(&mut self) {
        self.drop_pyramid();
        self.first.clear();
    }

    /// Points the first down pass at the pooled backdrop of `format` (new or resized).
    pub(super) fn bind_backdrop(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat, view: &wgpu::TextureView) {
        let bind = self.level_bind(device, view, &self.dummy);
        match self.first.iter_mut().find(|(f, _)| *f == format) {
            Some(slot) => slot.1 = bind,
            None => self.first.push((format, bind)),
        }
    }


    pub(super) fn ensure_composite(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        self.warmed.ensure_composite(device, format);
    }

    /// Grows the level uniform buffer when a frame holds more than `self.capacity` blur records,
    /// rebuilding the bind groups that reference it. Returns the usable slot capacity.
    fn ensure_capacity(&mut self, device: &wgpu::Device, count: usize, backdrops: &[pass::Backdrop]) -> usize {
        let target = target_capacity(self.capacity, count, device.limits().max_buffer_size);
        if target <= self.capacity { return self.capacity; }
        let stride = SLOTS as u64 * SLOT;
        self.uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("backdrop blur levels"),
            size: target as u64 * stride,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        self.capacity = target;
        // Pyramid and backdrop bind groups reference `self.uniforms`; drop the pyramid so
        // `ensure_pyramid` recreates it, and rebind every pooled backdrop against the new buffer.
        self.pyramid = None;
        self.first.clear();
        for bd in backdrops { self.bind_backdrop(device, bd.format, &bd.view); }
        self.capacity
    }

    /// Makes the pyramid's level 0 fit `need` texels (in `STEP`s), shrinking back to `need` when
    /// `have` exceeds four times `need`'s area (matching `Renderer::backdrop_frame`).
    fn ensure_pyramid(&mut self, device: &wgpu::Device, need: [u32; 2], cap: [u32; 2]) {
        let have = self.pyramid.as_ref().map(|p| p.size);
        let size = pyramid_target_size(have, need, cap);
        if have == Some(size) { return; }
        let mips = MIPS;
        let chain = |label| {
            let t = device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
                mip_level_count: mips,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: layers::FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            (0..mips)
                .map(|m| t.create_view(&wgpu::TextureViewDescriptor { base_mip_level: m, mip_level_count: Some(1), ..Default::default() }))
                .collect::<Vec<_>>()
        };
        let (down, up) = (chain("backdrop blur down"), chain("backdrop blur up"));
        let m = down.len();
        let down_binds = (1..m).map(|k| self.level_bind(device, &down[k - 1], &self.dummy)).collect();
        let up_binds = (0..m.saturating_sub(1))
            .map(|k| (self.level_bind(device, &down[k + 1], &down[k]), (k + 2 < m).then(|| self.level_bind(device, &up[k + 1], &down[k]))))
            .collect();
        let result_bind = |label, view| device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(label),
            layout: &self.warmed.result_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.warmed.sampler) },
                wgpu::BindGroupEntry { binding: 2, resource: self.levels_binding() },
            ],
        });
        let result = result_bind("backdrop blur result", &up[0]);
        let mask = result_bind("backdrop blur mask", &self.white_view);
        self.pyramid = Some(Pyramid { size, down, up, down_binds, up_binds, result, mask });
    }

    /// Records the pyramid passes for `record`, reading the backdrop of `format`.
    fn encode(&self, encoder: &mut wgpu::CommandEncoder, format: wgpu::TextureFormat, record: &Record) {
        let (Some(pyramid), Some((_, first))) = (&self.pyramid, self.first.iter().find(|(f, _)| *f == format)) else { return };
        let scissor = |m: usize| {
            let (x, y, r, b) = level_scissor(record.region, record.origin, pyramid.size, m);
            (x, y, r - x, b - y)
        };
        let mut run = |pipeline: &wgpu::RenderPipeline, dst: &wgpu::TextureView, bind: &wgpu::BindGroup, m: usize, uniform: usize| {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("backdrop blur"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: dst,
                    depth_slice: None,
                    resolve_target: None,
                    // Taps never read past the scissor, so nothing outside it needs loading.
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            let (x, y, w, h) = scissor(m);
            pass.set_scissor_rect(x, y, w, h);
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, bind, &[((record.slot * SLOTS + uniform) as u64 * SLOT) as u32]);
            pass.draw(0..3, 0..1);
        };
        let n = record.levels;
        for m in 0..=n {
            if m == 0 { run(&self.warmed.down, &pyramid.down[0], first, 0, MIPS as usize) } else { run(&self.warmed.down, &pyramid.down[m], &pyramid.down_binds[m - 1], m, m) }
        }
        for m in (0..n).rev() {
            let (from_down, from_up) = &pyramid.up_binds[m];
            run(&self.warmed.up, &pyramid.up[m], if m + 1 == n { from_down } else { from_up.as_ref().unwrap() }, m, m);
        }
    }
}

impl Renderer {
    pub(super) fn has_backdrop_blur(&self) -> bool {
        self.backdrop_blur.as_ref().is_some_and(|b| !b.records.is_empty())
    }

    pub(super) fn has_backdrop_blur_at(&self, at: u32) -> bool {
        self.backdrop_blur.as_ref().is_some_and(|b| b.records.binary_search_by_key(&at, |r| r.at).is_ok())
    }

    /// Builds what this frame's backdrop blur records need and writes their pyramid uniforms.
    pub(super) fn prepare_backdrop_blur(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, (vw, vh): (u32, u32)) {
        if let Some(b) = &mut self.backdrop_blur { b.records.clear(); }
        let any = vw > 0
            && vh > 0
            && self.effects.iter().any(|(at, i)| {
                i.kind() == Some(Kind::BackdropBlur)
                    && self.effect_target(*at).is_some()
                    && plan_region(i, (vw, vh)).is_some()
            });
        if !any {
            if let Some(blur) = &mut self.backdrop_blur
                && blur.pyramid.is_some()
                && blur.pyramid_retention.step(pass::BackdropRetentionEvent::Unused)
                    == pass::BackdropRetentionEffect::Release
            {
                blur.drop_pyramid();
            }
            return;
        }
        let mut placed = self
            .backdrop_blur
            .as_mut()
            .map_or_else(Vec::new, |b| std::mem::take(&mut b.placed));
        placed.clear();
        let mut need = [STEP; 2];
        for (at, i) in &self.effects {
            if i.kind() != Some(Kind::BackdropBlur) || self.effect_target(*at).is_none() {
                continue;
            }
            let Some(plan) = plan_region(i, (vw, vh)) else { continue };
            for (n, size) in need.iter_mut().zip(plan.size) { *n = (*n).max(size); }
            placed.push((*at, plan.levels, plan.share, plan.region, plan.origin));
        }
        let staging = self.uploads.staging(device, queue);
        if self.backdrop_blur.is_none() {
            let mut blur = match self.harvest_warmed_backdrop_blur() {
                Some(warmed) => BackdropBlur::from_warmed(device, warmed),
                None => BackdropBlur::new(device, &self.bind_layout, self.uber_key),
            };
            for bd in &self.backdrops { blur.bind_backdrop(device, bd.format, &bd.view); }
            self.backdrop_blur = Some(blur);
        }
        let Some(blur) = &mut self.backdrop_blur else { return };
        blur.placed = placed;
        if !blur.white_uploaded {
            staging.write_texture_rect(&blur.white, 0, 0, 1, 1, &[255, 255, 255, 255]);
            blur.white_uploaded = true;
        }
        blur.ensure_composite(device, self.format);
        for (format, _) in &self.extra { blur.ensure_composite(device, *format); }
        if self.layers.targets.iter().any(Option::is_some) { blur.ensure_composite(device, layers::FORMAT); }
        // Where the active pooled copies sit in the window, and their size (`Renderer::backdrop_frame`:
        // the same for every active format). Prefer an active copy so an idle-counting copy from a
        // previous frame never supplies stale dimensions.
        let (corner, held) = self
            .backdrops
            .iter()
            .find(|b| b.format == self.format && b.retention == pass::BackdropRetention::Active)
            .or_else(|| self.backdrops.iter().find(|b| b.retention == pass::BackdropRetention::Active))
            .or_else(|| self.backdrops.first())
            .map_or(([0.0; 2], [vw as f32, vh as f32]), |b| {
                ([b.origin[0] as f32, b.origin[1] as f32], [b.texture.width() as f32, b.texture.height() as f32])
            });
        let slots = blur.ensure_capacity(device, blur.placed.len(), &self.backdrops);
        blur.placed.truncate(slots);
        if blur.placed.is_empty() { return; }
        // The window plus the most an aligned origin can sit before it.
        let cap = [vw, vh].map(|v| (v.div_ceil(2) + STEP).next_multiple_of(STEP));
        let _ = blur.pyramid_retention.step(pass::BackdropRetentionEvent::Used);
        blur.ensure_pyramid(device, need, cap);
        let Some(pyramid_size) = blur.pyramid.as_ref().map(|p| p.size) else { return };
        let extent = [pyramid_size[0] as f32 * 2.0, pyramid_size[1] as f32 * 2.0];
        blur.levels.clear();
        blur.levels.resize(blur.placed.len() * SLOTS * SLOT as usize, 0);
        for (slot, &(at, n, share, region, origin)) in blur.placed.iter().enumerate() {
            let inside = [(region[0] - origin[0]) / extent[0], (region[1] - origin[1]) / extent[1],
                (region[2] - origin[0]) / extent[0], (region[3] - origin[1]) / extent[1]];
            let place = [origin[0], origin[1], extent[0], extent[1]];
            for m in 0..SLOTS {
                // The first down pass reads the pooled backdrop, which holds the window from
                // `corner` for `held` pixels; the rest read the pyramid.
                let (region, map) = if m == MIPS as usize {
                    // Inset by half a texel to the centers of the copied pixels so bilinear taps
                    // never blend with uncopied padding texels beyond `region` in the pooled copy.
                    let inset = |lo: f32, hi: f32, c: f32, h: f32| {
                        let a = (lo.floor() - c + 0.5).max(0.5);
                        let b = (hi.ceil() - c - 0.5).min(h - 0.5);
                        if a <= b { (a / h, b / h) } else { let mid = (a + b) * 0.5 / h; (mid, mid) }
                    };
                    let (rx0, rx1) = inset(region[0], region[2], corner[0], held[0]);
                    let (ry0, ry1) = inset(region[1], region[3], corner[1], held[1]);
                    ([rx0, ry0, rx1, ry1],
                        [extent[0] / held[0], extent[1] / held[1], (origin[0] - corner[0]) / held[0], (origin[1] - corner[1]) / held[1]])
                } else {
                    (inside, [1.0, 1.0, 0.0, 0.0])
                };
                let level = Level { w: [if m + 1 == n { share } else { 1.0 }, 0.0, 0.0, 0.0], region, map, place };
                let at = (slot * SLOTS + m) * SLOT as usize;
                blur.levels[at..at + std::mem::size_of::<Level>()].copy_from_slice(bytemuck::bytes_of(&level));
            }
            blur.records.push(Record { at, slot, levels: n, region, origin });
        }
        staging.write_buffer(&blur.uniforms, 0, &blur.levels);
    }

    /// Draws the backdrop blur record at `at`: splits the pass to copy and blur what is below,
    /// then composites the blur inside the record's rounded rect and clip. Draws nothing (the
    /// element shows only its fill) when the pass can't be split or the record wasn't prepared.
    pub(super) fn draw_backdrop_blur(&self, pass: &mut ActivePass<'_, '_>, format: wgpu::TextureFormat, at: u32, instance: &Instance, target: Option<usize>) {
        let Some(blur) = &self.backdrop_blur else { return };
        let Ok(k) = blur.records.binary_search_by_key(&at, |r| r.at) else { return };
        let record = &blur.records[k];
        let (Some((_, composite)), Some(pyramid)) = (blur.warmed.composites.iter().find(|(f, _)| *f == format), &blur.pyramid) else { return };
        let (origin, size) = self.target_frame(target);
        let (r, c) = (instance.rect, instance.clip);
        let edge = |v: f32, o: f32, max: u32| (v - o).clamp(0.0, max as f32) as u32;
        let (x0, y0) = (edge(r[0].max(c[0]).floor(), origin[0], size[0]), edge(r[1].max(c[1]).floor(), origin[1], size[1]));
        let (x1, y1) = (edge((r[0] + r[2]).min(c[2]).ceil(), origin[0], size[0]), edge((r[1] + r[3]).min(c[3]).ceil(), origin[1], size[1]));
        if x1 <= x0 || y1 <= y0 { return; }
        let split = pass.split(self, format, origin, size, target.is_some(), Some(record.region), |encoder, backdrop| {
            blur.encode(encoder, backdrop.format, record);
        });
        if split.is_none() { return; }
        let scope = pass.scissor();
        let [sx, sy, sw, sh] = scope.unwrap_or([0, 0, size[0], size[1]]);
        let (x0, y0, x1, y1) = (x0.max(sx), y0.max(sy), x1.min(sx + sw), y1.min(sy + sh));
        if x1 > x0 && y1 > y0 {
            let bind = match target {
                Some(index) => &self.layers.targets[index].as_ref().unwrap().base,
                None => &self.bind_group,
            };
            let offset = [((record.slot * SLOTS) as u64 * SLOT) as u32];
            pass.set_scissor_rect(x0, y0, x1 - x0, y1 - y0);
            pass.set_bind_group(0, bind, &[]);
            pass.set_vertex_buffer(0, self.instances.slice(..));
            if target.is_none() && pass.is_opaque() {
                pass.set_pipeline(&composite.source_over);
                pass.set_bind_group(1, &pyramid.result, &offset);
                pass.draw(0..4, at..at + 1);
            } else {
                // Translucent targets (transparent windows, isolated layers, loaded surfaces):
                // SourceOver leaves `(1 - col.a * cov) * dst`, leaking sharp underlying pixels
                // and inflating alpha when `dst.a < 1`. Attenuate destination RGBA by `1 - cov`
                // first, then add premultiplied `col * cov` for exact `mix(dst, col, cov)`.
                pass.set_pipeline(&composite.erase);
                pass.set_bind_group(1, &pyramid.mask, &offset);
                pass.draw(0..4, at..at + 1);
                pass.set_pipeline(&composite.add);
                pass.set_bind_group(1, &pyramid.result, &offset);
                pass.draw(0..4, at..at + 1);
            }
        }
        pass.set_scissor(scope, size);
    }
}

#[cfg(test)]
#[path = "backdrop_blur_tests.rs"]
mod tests;
