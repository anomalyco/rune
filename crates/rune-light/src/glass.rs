//! Thick refracting glass over a lit frame (see `shaders/glass.wgsl` for the optics).
//!
//! ```
//! # use rune_light::{Glass, GlassLight, GlassRenderer, GlassSettings, LightRenderer};
//! # fn _draw(
//! #     glass: &mut GlassRenderer,
//! #     gi: &LightRenderer,
//! #     device: &rune_gpu::Device,
//! #     queue: &rune_gpu::Queue,
//! #     encoder: &mut rune_gpu::CommandEncoder,
//! #     lights: &[GlassLight],
//! #     lit: &rune_gpu::TextureView,
//! #     target: &rune_gpu::TextureView,
//! #     (x, y, w, h, s): (f32, f32, f32, f32, f32),
//! # ) {
//! let card = Glass::rounded(x, y, w, h, 40.0 * s).thickness(36.0 * s).bevel(28.0 * s).gap(10.0 * s);
//! glass.render(device, queue, encoder, &[card], lights, GlassSettings::default(), lit, gi.inspect().fluence, target);
//! # }
//! ```

#![forbid(unsafe_code)]

use crate::{FLAG_EMISSIVE, Prim};

/// One glass slab, in device px.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Glass {
    pub a: [f32; 4],
    pub b: [f32; 4],
    /// radius a, radius b, smooth-union k, morph a → b
    pub r: [f32; 4],
    /// thickness, bevel, gap above the UI, dome
    pub p0: [f32; 4],
    /// ior at 550 nm, dispersion n(400) − n(700), frost 0…1, presence 0…1
    pub p1: [f32; 4],
    /// absorption per px rgb (Beer–Lambert), rim glow from GI
    pub tint: [f32; 4],
}

const _: () = {
    assert!(std::mem::size_of::<Glass>() == 96);
    assert!(std::mem::offset_of!(Glass, a) == 0);
    assert!(std::mem::offset_of!(Glass, b) == 16);
    assert!(std::mem::offset_of!(Glass, r) == 32);
    assert!(std::mem::offset_of!(Glass, p0) == 48);
    assert!(std::mem::offset_of!(Glass, p1) == 64);
    assert!(std::mem::offset_of!(Glass, tint) == 80);
};

impl Glass {
    /// Crown glass (n = 1.5 at 550 nm, a little stronger dispersion than real for visibility), faintly green in depth.
    pub fn rounded(x: f32, y: f32, w: f32, h: f32, radius: f32) -> Glass {
        Glass {
            a: [x, y, w, h],
            b: [0.0; 4],
            r: [radius, 0.0, 0.0, 0.0],
            p0: [40.0, 30.0, 12.0, 0.0],
            p1: [1.5, 0.03, 0.0, 1.0],
            tint: [0.0016, 0.00045, 0.0011, 0.35],
        }
    }

    pub fn thickness(mut self, t: f32) -> Glass {
        self.p0[0] = t;
        self
    }

    /// Width of the rounded shoulder from the rim to the flat top.
    pub fn bevel(mut self, b: f32) -> Glass {
        self.p0[1] = b;
        self
    }

    /// Height of the bottom face above the UI.
    pub fn gap(mut self, g: f32) -> Glass {
        self.p0[2] = g;
        self
    }

    /// Extra height in the middle: a convex top that magnifies.
    pub fn dome(mut self, d: f32) -> Glass {
        self.p0[3] = d;
        self
    }

    pub fn ior(mut self, n: f32) -> Glass {
        self.p1[0] = n;
        self
    }

    pub fn dispersion(mut self, d: f32) -> Glass {
        self.p1[1] = d;
        self
    }

    pub fn frost(mut self, f: f32) -> Glass {
        self.p1[2] = f;
        self
    }

    /// Scales thickness, dome and shadow together: glass appears by lensing, not by fading.
    pub fn presence(mut self, p: f32) -> Glass {
        self.p1[3] = p;
        self
    }

    pub fn tint(mut self, absorb: [f32; 3]) -> Glass {
        self.tint[..3].copy_from_slice(&absorb);
        self
    }

    pub fn rim_glow(mut self, g: f32) -> Glass {
        self.tint[3] = g;
        self
    }

    /// Smooth-union a second rounded rect with blend radius `k`; `morph` moves the whole shape toward it.
    pub fn union(mut self, rect: [f32; 4], radius: f32, k: f32, morph: f32) -> Glass {
        self.b = rect;
        self.r[1] = radius;
        self.r[2] = k;
        self.r[3] = morph;
        self
    }
}

/// A glowing UI element as a sphere light for the glass's highlights.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlassLight {
    /// x, y, z, radius
    pub pos: [f32; 4],
    pub color: [f32; 4],
}

const _: () = {
    assert!(std::mem::size_of::<GlassLight>() == 32);
    assert!(std::mem::offset_of!(GlassLight, pos) == 0);
    assert!(std::mem::offset_of!(GlassLight, color) == 16);
};

impl GlassLight {
    /// From an emissive primitive: a sphere of the element's size, `z` px above the UI, radiance × `gain`.
    pub fn from_emitter(p: &Prim, z: f32, gain: f32) -> Option<GlassLight> {
        if p.flags() & FLAG_EMISSIVE == 0 {
            return None;
        }
        if !z.is_finite()
            || !gain.is_finite()
            || !p.rect.iter().all(|v| v.is_finite())
            || !p.emit[..3].iter().all(|v| v.is_finite())
        {
            return None;
        }
        let w = f64::from(p.rect[2]);
        let h = f64::from(p.rect[3]);
        let pos = [
            (f64::from(p.rect[0]) + w * 0.5) as f32,
            (f64::from(p.rect[1]) + h * 0.5) as f32,
            z,
            (0.5 * (w * h).max(0.0).sqrt()) as f32,
        ];
        let color = [p.emit[0] * gain, p.emit[1] * gain, p.emit[2] * gain, 0.0];
        if !pos.iter().all(|v| v.is_finite()) || !color[..3].iter().all(|v| v.is_finite()) {
            return None;
        }
        Some(GlassLight { pos, color })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct GlassSettings {
    /// Environment (studio) reflection strength.
    pub env: f32,
    /// Drop shadow strength, offset and blur (px).
    pub shadow: f32,
    pub shadow_offset: [f32; 2],
    pub shadow_blur: f32,
    /// Caustic ring strength.
    pub caustic: f32,
}

impl Default for GlassSettings {
    fn default() -> Self {
        GlassSettings { env: 1.0, shadow: 0.35, shadow_offset: [8.0, 22.0], shadow_blur: 30.0, caustic: 0.6 }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct GlassU {
    pub(crate) size: [f32; 4],
    pub(crate) misc: [f32; 4],
    pub(crate) shadow: [f32; 4],
}

const _: () = {
    assert!(std::mem::size_of::<GlassU>() == 48);
    assert!(std::mem::offset_of!(GlassU, size) == 0);
    assert!(std::mem::offset_of!(GlassU, misc) == 16);
    assert!(std::mem::offset_of!(GlassU, shadow) == 32);
};

impl GlassU {
    #[inline]
    const fn to_rows(&self) -> [[f32; 4]; 3] {
        [self.size, self.misc, self.shadow]
    }
}

/// Initial storage capacity for glass slabs before growing on demand.
const INITIAL_GLASS: usize = 8;
/// Initial storage capacity for glass lights before growing on demand.
const INITIAL_GLIGHTS: usize = 32;
/// Largest consecutive integer represented exactly by `f32` (`u.size.zw` in `glass.wgsl`).
const MAX_SHADER_COUNT: usize = 1 << 24;
const LEVELS: u32 = 7;

/// Returned by [`GlassRenderer::try_render`] when `glass` or `lights` exceeds the renderer's
/// per-frame capacity (bounded by the device's storage-buffer binding limit and the shader's
/// exact `f32` count range `1 << 24`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GlassCapacityError {
    pub glass: usize,
    pub max_glass: usize,
    pub lights: usize,
    pub max_lights: usize,
}

impl std::fmt::Display for GlassCapacityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "glass render input exceeds capacity: {} slabs (max {}), {} lights (max {})",
            self.glass, self.max_glass, self.lights, self.max_lights
        )
    }
}

impl std::error::Error for GlassCapacityError {}

/// Maximum number of `stride`-byte items that fit inside a single read-only storage binding and
/// round-trip losslessly through `glass.wgsl`'s `f32` uniform counts (`u.size.zw`).
fn max_storage_items(limits: &rune_gpu::Limits, stride: usize) -> usize {
    if stride == 0 {
        return 0;
    }
    let max_bytes = limits.max_buffer_size.min(limits.max_storage_buffer_binding_size);
    let by_bytes = max_bytes / (stride as u64);
    usize::try_from(by_bytes).unwrap_or(usize::MAX).min(MAX_SHADER_COUNT)
}

/// Computes the next storage-buffer capacity for `needed` items within `max_cap`.
/// Keeps `current` when `needed <= current`, returns `None` when `needed > max_cap`, and
/// otherwise rounds up to the next power of two clamped to `max_cap`.
fn next_storage_capacity(current: usize, needed: usize, max_cap: usize) -> Option<usize> {
    if needed > max_cap {
        return None;
    }
    if needed <= current {
        return Some(current);
    }
    let grown = needed.checked_next_power_of_two().unwrap_or(max_cap).min(max_cap);
    Some(grown.max(needed))
}

/// Validates both slice lengths atomically and returns target `(glass_cap, lights_cap)`.
fn plan_capacities(
    glass_cap: usize,
    glass_len: usize,
    max_glass: usize,
    lights_cap: usize,
    lights_len: usize,
    max_lights: usize,
) -> Result<(usize, usize), GlassCapacityError> {
    let err = || GlassCapacityError { glass: glass_len, max_glass, lights: lights_len, max_lights };
    let target_glass = next_storage_capacity(glass_cap, glass_len, max_glass).ok_or_else(err)?;
    let target_lights = next_storage_capacity(lights_cap, lights_len, max_lights).ok_or_else(err)?;
    Ok((target_glass, target_lights))
}

fn storage_buffer(device: &rune_gpu::Device, label: &str, cap: usize, stride: usize) -> rune_gpu::Buffer {
    device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some(label),
        size: (cap.max(1) as u64) * (stride as u64),
        usage: rune_gpu::BufferUsages::STORAGE | rune_gpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

pub struct GlassRenderer {
    /// The size it was made for; make a new one when the target changes size.
    pub width: u32,
    pub height: u32,
    /// Mips in the frost pyramid (fewer than `LEVELS` for small targets).
    mips: u32,
    uniform: rune_gpu::Buffer,
    glass: rune_gpu::Buffer,
    glass_cap: usize,
    max_glass: usize,
    lights: rune_gpu::Buffer,
    lights_cap: usize,
    max_lights: usize,
    sampler: rune_gpu::Sampler,
    pipe: rune_gpu::RenderPipeline,
    bgl: rune_gpu::BindGroupLayout,
    down: rune_gpu::RenderPipeline,
    down_bgl: rune_gpu::BindGroupLayout,
    pyramid: rune_gpu::TextureView,
    levels: Vec<rune_gpu::TextureView>,
    down_bgs: Vec<rune_gpu::BindGroup>,
    /// The pyramid's first level, keyed on the backdrop.
    first_bg: crate::BindCache<rune_gpu::TextureView>,
    /// Keyed on the backdrop and fluence; cleared whenever `glass` or `lights` grows.
    bg: crate::BindCache<[rune_gpu::TextureView; 2]>,
    staging: Option<rune_staging::Staging>,
}

pub(crate) fn section(name: &str) -> &'static str {
    #[cfg(any(target_arch = "wasm32", all(any(all(target_vendor = "apple", feature = "metal-backend", not(feature = "metal-wgsl-compiler"), not(feature = "wgsl-compiler")), all(target_os = "windows", not(feature = "wgsl-compiler")), all(any(target_os = "linux", target_os = "android"), not(feature = "wgsl-compiler"))), not(test))))]
    {
        if name == "pyramid" { crate::wgsl::GLASS_PYRAMID } else { crate::wgsl::GLASS }
    }
    #[cfg(all(not(target_arch = "wasm32"), not(all(any(all(target_vendor = "apple", feature = "metal-backend", not(feature = "metal-wgsl-compiler"), not(feature = "wgsl-compiler")), all(target_os = "windows", not(feature = "wgsl-compiler")), all(any(target_os = "linux", target_os = "android"), not(feature = "wgsl-compiler"))), not(test)))))]
    {
        let src = crate::wgsl::GLASS;
        let (main, pyr) = src.split_once("// ---- pyramid ----").unwrap_or((src, ""));
        if name == "pyramid" { pyr } else { main }
    }
}

/// Dimensions of each level in the glass frost pyramid for a target of `(width, height)`.
pub(crate) fn pyramid_mip_dims(width: u32, height: u32) -> Vec<(u32, u32)> {
    let half = (width.div_ceil(2).max(1), height.div_ceil(2).max(1));
    let mips = LEVELS.min(32 - half.0.max(half.1).leading_zeros());
    (0..mips).map(|k| ((half.0 >> k).max(1), (half.1 >> k).max(1))).collect()
}

impl GlassRenderer {
    pub fn new(device: &rune_gpu::Device, width: u32, height: u32, format: rune_gpu::TextureFormat) -> GlassRenderer {
        crate::metal::register_builtin_library();
        crate::dxbc::register_builtin_library();
        crate::spv::register_builtin_library();
        let f = rune_gpu::ShaderStages::FRAGMENT;
        let limits = device.limits();
        let max_glass = max_storage_items(&limits, std::mem::size_of::<Glass>());
        let max_lights = max_storage_items(&limits, std::mem::size_of::<GlassLight>());
        let glass_cap = INITIAL_GLASS.min(max_glass);
        let lights_cap = INITIAL_GLIGHTS.min(max_lights);
        let uniform = device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("glass u"),
            size: std::mem::size_of::<GlassU>() as u64,
            usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let glass = storage_buffer(device, "glass", glass_cap, std::mem::size_of::<Glass>());
        let lights = storage_buffer(device, "glass lights", lights_cap, std::mem::size_of::<GlassLight>());
        let sampler = device.create_sampler(&rune_gpu::SamplerDescriptor {
            label: Some("glass linear"),
            mag_filter: rune_gpu::FilterMode::Linear,
            min_filter: rune_gpu::FilterMode::Linear,
            mipmap_filter: rune_gpu::MipmapFilterMode::Linear,
            address_mode_u: rune_gpu::AddressMode::ClampToEdge,
            address_mode_v: rune_gpu::AddressMode::ClampToEdge,
            ..Default::default()
        });
        let bgl = crate::layout(
            device,
            "glass",
            &[
                crate::bgl::uniform(0, f),
                crate::bgl::storage(1, f),
                crate::bgl::storage(2, f),
                crate::bgl::f2(3, f),
                crate::bgl::f2(4, f),
                crate::bgl::f2(5, f),
                crate::bgl::sampler(6, f),
            ],
        );
        let pipeline = |label: &str,
                        src: &'static str,
                        vs: &str,
                        fs: &str,
                        fs_module: Option<&rune_gpu::ShaderModule>,
                        layout: &rune_gpu::BindGroupLayout,
                        fmt: rune_gpu::TextureFormat| {
            let m = device.create_shader_module(rune_gpu::ShaderModuleDescriptor { label: Some(label), source: rune_gpu::ShaderSource::Wgsl(src.into()) });
            let pl = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(layout)], immediate_size: 0 });
            device.create_render_pipeline(&rune_gpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&pl),
                vertex: rune_gpu::VertexState { module: &m, entry_point: Some(vs), compilation_options: Default::default(), buffers: &[] },
                primitive: rune_gpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(rune_gpu::FragmentState {
                    module: fs_module.unwrap_or(&m),
                    entry_point: Some(fs),
                    compilation_options: Default::default(),
                    targets: &[Some(rune_gpu::ColorTargetState { format: fmt, blend: None, write_mask: rune_gpu::ColorWrites::ALL })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        #[cfg(target_os = "windows")]
        let warp_fs = crate::dxbc::warp_glass_fs_module(device);
        #[cfg(not(target_os = "windows"))]
        let warp_fs: Option<rune_gpu::ShaderModule> = None;
        let pipe = pipeline("glass", section("glass"), "vs", "fs", warp_fs.as_ref(), &bgl, format);
        let down_bgl = crate::layout(device, "glass down", &[crate::bgl::f2(0, f), crate::bgl::sampler(1, f)]);
        let down = pipeline("glass down", section("pyramid"), "vs_down", "fs_down", None, &down_bgl, rune_gpu::TextureFormat::Rgba16Float);
        let dims = pyramid_mip_dims(width, height);
        let half = dims[0];
        let mips = dims.len() as u32;
        let tex = device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("glass pyramid"),
            size: rune_gpu::Extent3d { width: half.0, height: half.1, depth_or_array_layers: 1 },
            mip_level_count: mips,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: rune_gpu::TextureFormat::Rgba16Float,
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let pyramid = tex.create_view(&Default::default());
        let levels: Vec<rune_gpu::TextureView> = (0..mips)
            .map(|k| tex.create_view(&rune_gpu::TextureViewDescriptor { base_mip_level: k, mip_level_count: Some(1), ..Default::default() }))
            .collect();
        let down_bgs = (1..mips as usize)
            .map(|k| crate::bind(device, &down_bgl, [crate::tv(&levels[k - 1]), rune_gpu::BindingResource::Sampler(&sampler)]))
            .collect();
        GlassRenderer {
            width,
            height,
            mips,
            uniform,
            glass,
            glass_cap,
            max_glass,
            lights,
            lights_cap,
            max_lights,
            sampler,
            pipe,
            bgl,
            down,
            down_bgl,
            pyramid,
            levels,
            down_bgs,
            first_bg: crate::BindCache::new(),
            bg: crate::BindCache::new(),
            staging: None,
        }
    }

    /// Maximum number of glass slabs accepted in one frame on this device.
    pub fn max_glass(&self) -> usize {
        self.max_glass
    }

    /// Maximum number of glass lights accepted in one frame on this device.
    pub fn max_lights(&self) -> usize {
        self.max_lights
    }

    /// Currently allocated storage capacity in glass slabs (grows on demand up to [`Self::max_glass`]).
    pub fn glass_capacity(&self) -> usize {
        self.glass_cap
    }

    /// Currently allocated storage capacity in glass lights (grows on demand up to [`Self::max_lights`]).
    pub fn light_capacity(&self) -> usize {
        self.lights_cap
    }

    fn pass<'a>(encoder: &'a mut rune_gpu::CommandEncoder, target: &'a rune_gpu::TextureView, label: &'a str) -> rune_gpu::RenderPass<'a> {
        encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: Some(label),
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::BLACK), store: rune_gpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        })
    }

    /// Draw `backdrop` (the lit frame, linear, filterable) with all `glass` slabs and `lights`
    /// over it into `target` (a different texture), preserving slice order.
    /// `fluence` is the GI's fluence ([`crate::Inspect::fluence`]), or any black texture.
    ///
    /// Storage buffers grow on demand (power-of-two, clamped to [`Self::max_glass`] and
    /// [`Self::max_lights`]), so steady frames allocate nothing. Returns [`Err`] without growing
    /// buffers or recording passes if either slice exceeds its capacity ceiling.
    #[allow(clippy::too_many_arguments)]
    pub fn try_render(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        glass: &[Glass],
        lights: &[GlassLight],
        settings: GlassSettings,
        backdrop: &rune_gpu::TextureView,
        fluence: &rune_gpu::TextureView,
        target: &rune_gpu::TextureView,
    ) -> Result<(), GlassCapacityError> {
        let (target_glass, target_lights) =
            plan_capacities(self.glass_cap, glass.len(), self.max_glass, self.lights_cap, lights.len(), self.max_lights)?;
        let mut grew = false;
        if target_glass > self.glass_cap {
            self.glass = storage_buffer(device, "glass", target_glass, std::mem::size_of::<Glass>());
            self.glass_cap = target_glass;
            grew = true;
        }
        if target_lights > self.lights_cap {
            self.lights = storage_buffer(device, "glass lights", target_lights, std::mem::size_of::<GlassLight>());
            self.lights_cap = target_lights;
            grew = true;
        }
        if grew {
            self.bg.clear();
        }
        let ng = glass.len();
        let nl = lights.len();
        let staging = self.staging.get_or_insert_with(|| rune_staging::Staging::new(device, queue));
        staging.write_buffer(&self.glass, 0, bytemuck::cast_slice(glass));
        staging.write_buffer(&self.lights, 0, bytemuck::cast_slice(lights));
        let u = GlassU {
            size: [self.width as f32, self.height as f32, ng as f32, nl as f32],
            misc: [self.mips as f32, settings.env, settings.shadow, settings.caustic],
            shadow: [settings.shadow_offset[0], settings.shadow_offset[1], settings.shadow_blur, 0.0],
        };
        staging.write_buffer(&self.uniform, 0, bytemuck::bytes_of(&u.to_rows()));
        staging.flush(encoder);
        if ng > 0 {
            let first = self.first_bg.get(backdrop.clone(), || {
                crate::bind(device, &self.down_bgl, [crate::tv(backdrop), rune_gpu::BindingResource::Sampler(&self.sampler)])
            });
            for k in 0..self.mips as usize {
                let mut pass = Self::pass(encoder, &self.levels[k], "glass pyramid");
                pass.set_pipeline(&self.down);
                pass.set_bind_group(0, if k == 0 { first } else { &self.down_bgs[k - 1] }, &[]);
                pass.draw(0..3, 0..1);
            }
        }
        let bg = self.bg.get([backdrop.clone(), fluence.clone()], || {
            crate::bind(
                device,
                &self.bgl,
                [
                    self.uniform.as_entire_binding(),
                    self.glass.as_entire_binding(),
                    self.lights.as_entire_binding(),
                    crate::tv(backdrop),
                    crate::tv(&self.pyramid),
                    crate::tv(fluence),
                    rune_gpu::BindingResource::Sampler(&self.sampler),
                ],
            )
        });
        let mut pass = Self::pass(encoder, target, "glass");
        pass.set_pipeline(&self.pipe);
        pass.set_bind_group(0, bg, &[]);
        pass.draw(0..3, 0..1);
        Ok(())
    }

    /// Draw `backdrop` (the lit frame, linear, filterable) with all `glass` slabs and `lights`
    /// over it into `target` (a different texture), preserving slice order.
    /// `fluence` is the GI's fluence ([`crate::Inspect::fluence`]), or any black texture.
    ///
    /// Storage buffers grow on demand up to [`Self::max_glass`] and [`Self::max_lights`] instead
    /// of silently discarding slabs or lights.
    ///
    /// # Panics
    ///
    /// Panics if `glass.len() > self.max_glass()` or `lights.len() > self.max_lights()`. Use
    /// [`Self::try_render`] to handle capacity overflow without panicking.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        glass: &[Glass],
        lights: &[GlassLight],
        settings: GlassSettings,
        backdrop: &rune_gpu::TextureView,
        fluence: &rune_gpu::TextureView,
        target: &rune_gpu::TextureView,
    ) {
        if let Err(err) = self.try_render(device, queue, encoder, glass, lights, settings, backdrop, fluence, target) {
            capacity_panic(&err);
        }
    }
}

/// Out-of-line panic for [`GlassRenderer::render`], so the formatting stays off its hot path;
/// `#[track_caller]` still reports the `render` call site.
#[cold]
#[inline(never)]
#[track_caller]
fn capacity_panic(err: &GlassCapacityError) -> ! {
    panic!("{err}");
}

#[cfg(test)]
#[path = "glass_tests.rs"]
mod tests;
