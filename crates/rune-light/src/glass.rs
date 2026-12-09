//! Thick refracting glass over a lit frame (see `shaders/glass.wgsl` for the optics).
//!
//! ```
//! # use rune_light::{Glass, GlassLight, GlassRenderer, GlassSettings, LightRenderer};
//! # fn _draw(
//! #     glass: &mut GlassRenderer,
//! #     gi: &LightRenderer,
//! #     device: &wgpu::Device,
//! #     queue: &wgpu::Queue,
//! #     encoder: &mut wgpu::CommandEncoder,
//! #     lights: &[GlassLight],
//! #     lit: &wgpu::TextureView,
//! #     target: &wgpu::TextureView,
//! #     (x, y, w, h, s): (f32, f32, f32, f32, f32),
//! # ) {
//! let card = Glass::rounded(x, y, w, h, 40.0 * s).thickness(36.0 * s).bevel(28.0 * s).gap(10.0 * s);
//! glass.render(device, queue, encoder, &[card], lights, GlassSettings::default(), lit, gi.inspect().fluence, target);
//! # }
//! ```

use bytemuck::{Pod, Zeroable};

use crate::{FLAG_EMISSIVE, Prim};

/// One glass slab, in device px.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable, PartialEq)]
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
#[derive(Clone, Copy, Debug, Pod, Zeroable, PartialEq)]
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
        let r = 0.5 * (p.rect[2] * p.rect[3]).sqrt();
        Some(GlassLight {
            pos: [p.rect[0] + p.rect[2] * 0.5, p.rect[1] + p.rect[3] * 0.5, z, r],
            color: [p.emit[0] * gain, p.emit[1] * gain, p.emit[2] * gain, 0.0],
        })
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
#[derive(Clone, Copy, Pod, Zeroable)]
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

const MAX_GLASS: usize = 8;
const MAX_GLIGHTS: usize = 32;
const LEVELS: u32 = 7;

pub struct GlassRenderer {
    /// The size it was made for; make a new one when the target changes size.
    pub width: u32,
    pub height: u32,
    /// Mips in the frost pyramid (fewer than `LEVELS` for small targets).
    mips: u32,
    uniform: wgpu::Buffer,
    glass: wgpu::Buffer,
    lights: wgpu::Buffer,
    sampler: wgpu::Sampler,
    pipe: wgpu::RenderPipeline,
    bgl: wgpu::BindGroupLayout,
    down: wgpu::RenderPipeline,
    down_bgl: wgpu::BindGroupLayout,
    pyramid: wgpu::TextureView,
    levels: Vec<wgpu::TextureView>,
    down_bgs: Vec<wgpu::BindGroup>,
    /// The pyramid's first level, keyed on the backdrop.
    first_bg: crate::BindCache<wgpu::TextureView>,
    /// Keyed on the backdrop and fluence.
    bg: crate::BindCache<[wgpu::TextureView; 2]>,
    staging: Option<rune_staging::Staging>,
}

pub(crate) fn section(name: &str) -> String {
    let src = include_str!("shaders/glass.wgsl");
    let (main, pyr) = src.split_once("// ---- pyramid ----").unwrap_or((src, ""));
    if name == "pyramid" {
        pyr.to_string()
    } else {
        main.to_string()
    }
}

/// Dimensions of each level in the glass frost pyramid for a target of `(width, height)`.
pub(crate) fn pyramid_mip_dims(width: u32, height: u32) -> Vec<(u32, u32)> {
    let half = (width.div_ceil(2).max(1), height.div_ceil(2).max(1));
    let mips = LEVELS.min(32 - half.0.max(half.1).leading_zeros());
    (0..mips).map(|k| ((half.0 >> k).max(1), (half.1 >> k).max(1))).collect()
}

impl GlassRenderer {
    pub fn new(device: &wgpu::Device, width: u32, height: u32, format: wgpu::TextureFormat) -> GlassRenderer {
        let f = wgpu::ShaderStages::FRAGMENT;
        let buf = |label, size, usage| device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size, usage, mapped_at_creation: false });
        use wgpu::BufferUsages as B;
        let uniform = buf("glass u", std::mem::size_of::<GlassU>() as u64, B::UNIFORM | B::COPY_DST);
        let glass = buf("glass", (MAX_GLASS * std::mem::size_of::<Glass>()) as u64, B::STORAGE | B::COPY_DST);
        let lights = buf("glass lights", (MAX_GLIGHTS * std::mem::size_of::<GlassLight>()) as u64, B::STORAGE | B::COPY_DST);
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("glass linear"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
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
        let pipeline = |label: &str, src: String, vs: &str, fs: &str, layout: &wgpu::BindGroupLayout, fmt: wgpu::TextureFormat| {
            let m = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some(label), source: wgpu::ShaderSource::Wgsl(src.into()) });
            let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(layout)], immediate_size: 0 });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&pl),
                vertex: wgpu::VertexState { module: &m, entry_point: Some(vs), compilation_options: Default::default(), buffers: &[] },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &m,
                    entry_point: Some(fs),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState { format: fmt, blend: None, write_mask: wgpu::ColorWrites::ALL })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let pipe = pipeline("glass", section("glass"), "vs", "fs", &bgl, format);
        let down_bgl = crate::layout(device, "glass down", &[crate::bgl::f2(0, f), crate::bgl::sampler(1, f)]);
        let down = pipeline("glass down", section("pyramid"), "vs_down", "fs_down", &down_bgl, wgpu::TextureFormat::Rgba16Float);
        let dims = pyramid_mip_dims(width, height);
        let half = dims[0];
        let mips = dims.len() as u32;
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("glass pyramid"),
            size: wgpu::Extent3d { width: half.0, height: half.1, depth_or_array_layers: 1 },
            mip_level_count: mips,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let pyramid = tex.create_view(&Default::default());
        let levels: Vec<wgpu::TextureView> = (0..mips)
            .map(|k| tex.create_view(&wgpu::TextureViewDescriptor { base_mip_level: k, mip_level_count: Some(1), ..Default::default() }))
            .collect();
        let down_bgs = (1..mips as usize)
            .map(|k| crate::bind(device, &down_bgl, [crate::tv(&levels[k - 1]), wgpu::BindingResource::Sampler(&sampler)]))
            .collect();
        GlassRenderer { width, height, mips, uniform, glass, lights, sampler, pipe, bgl, down, down_bgl, pyramid, levels, down_bgs, first_bg: crate::BindCache::new(), bg: crate::BindCache::new(), staging: None }
    }

    fn pass<'a>(encoder: &'a mut wgpu::CommandEncoder, target: &'a wgpu::TextureView, label: &'a str) -> wgpu::RenderPass<'a> {
        encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some(label),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        })
    }

    /// Draw `backdrop` (the lit frame, linear, filterable) with `glass` over it into `target` (a different texture).
    /// `fluence` is the GI's fluence ([`crate::Inspect::fluence`]), or any black texture.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        glass: &[Glass],
        lights: &[GlassLight],
        settings: GlassSettings,
        backdrop: &wgpu::TextureView,
        fluence: &wgpu::TextureView,
        target: &wgpu::TextureView,
    ) {
        let ng = glass.len().min(MAX_GLASS);
        let nl = lights.len().min(MAX_GLIGHTS);
        let staging = self.staging.get_or_insert_with(|| rune_staging::Staging::new(device, queue));
        staging.write_buffer(&self.glass, 0, bytemuck::cast_slice(&glass[..ng]));
        staging.write_buffer(&self.lights, 0, bytemuck::cast_slice(&lights[..nl]));
        let u = GlassU {
            size: [self.width as f32, self.height as f32, ng as f32, nl as f32],
            misc: [self.mips as f32, settings.env, settings.shadow, settings.caustic],
            shadow: [settings.shadow_offset[0], settings.shadow_offset[1], settings.shadow_blur, 0.0],
        };
        staging.write_buffer(&self.uniform, 0, bytemuck::bytes_of(&u));
        staging.flush(encoder);
        if ng > 0 {
            let first = self.first_bg.get(backdrop.clone(), || {
                crate::bind(device, &self.down_bgl, [crate::tv(backdrop), wgpu::BindingResource::Sampler(&self.sampler)])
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
                    wgpu::BindingResource::Sampler(&self.sampler),
                ],
            )
        });
        let mut pass = Self::pass(encoder, target, "glass");
        pass.set_pipeline(&self.pipe);
        pass.set_bind_group(0, bg, &[]);
        pass.draw(0..3, 0..1);
    }
}

#[cfg(test)]
mod tests {
    use super::pyramid_mip_dims;

    /// Interpolated `in.uv` emitted by `vs_down` at destination pixel centre `(ix + 0.5, iy + 0.5)`.
    fn fullscreen_uv(ix: u32, iy: u32, dst_w: u32, dst_h: u32) -> (f64, f64) {
        // Clip-space triangle vertices for vi = 0, 1, 2:
        // p0 = (0, 0) -> clip (-1, -1), uv (0, 1)
        // p1 = (2, 0) -> clip ( 3, -1), uv (2, 1)
        // p2 = (0, 2) -> clip (-1,  3), uv (0, -1)
        let ndc_x = 2.0 * (f64::from(ix) + 0.5) / f64::from(dst_w) - 1.0;
        let ndc_y = 1.0 - 2.0 * (f64::from(iy) + 0.5) / f64::from(dst_h);
        let w1 = (ndc_x + 1.0) / 4.0;
        let w2 = (ndc_y + 1.0) / 4.0;
        let w0 = 1.0 - w1 - w2;
        let u = w0 * 0.0 + w1 * 2.0 + w2 * 0.0;
        let v = w0 * 1.0 + w1 * 1.0 + w2 * -1.0;
        (u, v)
    }

    #[test]
    fn fs_down_uv_matches_legacy_on_even_transitions_and_stays_symmetric_on_odd_mips() {
        for &(w, h) in &[(1, 1), (64, 64), (96, 80), (101, 77), (127, 95), (1280, 720), (1920, 1080)] {
            let dims = pyramid_mip_dims(w, h);
            let mut src = (w, h);
            for (level, &(dw, dh)) in dims.iter().enumerate() {
                // Mirror symmetry and strict (0, 1) bounds (no overshoot on div_ceil(2) mip 0).
                for ix in [0, dw / 2, dw - 1] {
                    let (u, _) = fullscreen_uv(ix, 0, dw, dh);
                    let (u_mir, _) = fullscreen_uv(dw - 1 - ix, 0, dw, dh);
                    assert!(u > 0.0 && u < 1.0, "{w}x{h} mip {level} ({dw}x{dh}) ix={ix}: u={u}");
                    assert!((u + u_mir - 1.0).abs() < 1e-12, "{w}x{h} mip {level} x mirror: {u} + {u_mir}");
                    if src.0 == dw * 2 {
                        let legacy = (f64::from(ix) + 0.5) * 2.0 / f64::from(src.0);
                        assert!((u - legacy).abs() < 1e-12, "{w}x{h} mip {level} even-x parity");
                    }
                }
                for iy in [0, dh / 2, dh - 1] {
                    let (_, v) = fullscreen_uv(0, iy, dw, dh);
                    let (_, v_mir) = fullscreen_uv(0, dh - 1 - iy, dw, dh);
                    assert!(v > 0.0 && v < 1.0, "{w}x{h} mip {level} ({dw}x{dh}) iy={iy}: v={v}");
                    assert!((v + v_mir - 1.0).abs() < 1e-12, "{w}x{h} mip {level} y mirror: {v} + {v_mir}");
                    if src.1 == dh * 2 {
                        let legacy = (f64::from(iy) + 0.5) * 2.0 / f64::from(src.1);
                        assert!((v - legacy).abs() < 1e-12, "{w}x{h} mip {level} even-y parity");
                    }
                }
                if dw % 2 == 1 {
                    let (uc, _) = fullscreen_uv(dw / 2, 0, dw, dh);
                    assert!((uc - 0.5).abs() < 1e-12, "{w}x{h} mip {level} odd-w center: {uc}");
                }
                if dh % 2 == 1 {
                    let (_, vc) = fullscreen_uv(0, dh / 2, dw, dh);
                    assert!((vc - 0.5).abs() < 1e-12, "{w}x{h} mip {level} odd-h center: {vc}");
                }
                src = (dw, dh);
            }
        }
    }

    #[test]
    fn pyramid_mip_dims_match_odd_and_16_9_chains() {
        assert_eq!(pyramid_mip_dims(101, 77), vec![(51, 39), (25, 19), (12, 9), (6, 4), (3, 2), (1, 1)]);
        assert_eq!(pyramid_mip_dims(127, 95), vec![(64, 48), (32, 24), (16, 12), (8, 6), (4, 3), (2, 1), (1, 1)]);
        assert_eq!(
            pyramid_mip_dims(1280, 720),
            vec![(640, 360), (320, 180), (160, 90), (80, 45), (40, 22), (20, 11), (10, 5)]
        );
    }
}
