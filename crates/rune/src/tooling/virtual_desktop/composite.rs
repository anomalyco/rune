//! GPU backdrop, rounded-window, and blurred-shadow compositing for `--desktop`.

use std::path::Path;

use crate::render::{Gpu, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR};

/// Shadows of the key window and of the others: blur sigma, downward offset (points), opacity.
pub(super) const KEY_SHADOW: (f32, f32, f32) = (14.0, 14.0, 0.5);
pub(super) const SHADOW: (f32, f32, f32) = (6.0, 5.0, 0.32);
/// Shadow masks are this many window pixels to a texel.
pub(super) const DOWN: u32 = 4;
/// Largest backdrop image, in pixels per side, decoded.
#[cfg(any(feature = "png", test))]
pub(super) const MAX_BACKDROP: u32 = 16384;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub(super) struct Uniform {
    /// Window top-left and size, in output pixels.
    pub(super) origin: [f32; 2],
    pub(super) size: [f32; 2],
    pub(super) out_size: [f32; 2],
    pub(super) shadow_offset: [f32; 2],
    pub(super) mask_size: [f32; 2],
    pub(super) radius: f32,
    /// Window pixels of shadow mask around the window.
    pub(super) pad: f32,
    /// Blur sigma in mask texels.
    pub(super) sigma: f32,
    pub(super) opacity: f32,
    pub(super) window_opacity: f32,
    pub(super) _unused: f32,
}

const _: () = {
    use std::mem::{offset_of, size_of};
    assert!(size_of::<Uniform>() == 64);
    assert!(offset_of!(Uniform, origin) == 0);
    assert!(offset_of!(Uniform, size) == 8);
    assert!(offset_of!(Uniform, out_size) == 16);
    assert!(offset_of!(Uniform, shadow_offset) == 24);
    assert!(offset_of!(Uniform, mask_size) == 32);
    assert!(offset_of!(Uniform, radius) == 40);
    assert!(offset_of!(Uniform, pad) == 44);
    assert!(offset_of!(Uniform, sigma) == 48);
    assert!(offset_of!(Uniform, opacity) == 52);
    assert!(offset_of!(Uniform, window_opacity) == 56);
    assert!(offset_of!(Uniform, _unused) == 60);
};

pub(super) const SHADER: &str = r#"
struct W {
    origin: vec2<f32>,
    size: vec2<f32>,
    out_size: vec2<f32>,
    shadow_offset: vec2<f32>,
    mask_size: vec2<f32>,
    radius: f32,
    pad: f32,
    sigma: f32,
    opacity: f32,
    window_opacity: f32,
    unused: f32,
};
@group(0) @binding(0) var<uniform> w: W;
@group(0) @binding(1) var tex: texture_2d<f32>;
@group(0) @binding(2) var samp: sampler;

const DOWN: f32 = 4.0;

fn corner(i: u32) -> vec2<f32> {
    let c = array(vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(0.0, 1.0), vec2(0.0, 1.0), vec2(1.0, 0.0), vec2(1.0, 1.0));
    return c[i];
}
fn clip(p: vec2<f32>) -> vec4<f32> {
    return vec4(p.x / w.out_size.x * 2.0 - 1.0, 1.0 - p.y / w.out_size.y * 2.0, 0.0, 1.0);
}
@vertex fn vs_full(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let points = array(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
    return vec4(points[i], 0.0, 1.0);
}
@vertex fn vs_window(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    return clip(w.origin + corner(i) * w.size);
}
@vertex fn vs_shadow(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    return clip(w.origin + w.shadow_offset - vec2(w.pad) + corner(i) * (w.size + 2.0 * w.pad));
}

// Signed distance to the window's rounded rect; p in window pixels.
fn rounded(p: vec2<f32>) -> f32 {
    let half = w.size * 0.5;
    let r = min(w.radius, min(half.x, half.y));
    let q = abs(p - half) - half + vec2(r);
    return length(max(q, vec2(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

@fragment fn fs_backdrop(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    return textureLoad(tex, vec2<i32>(p.xy), 0);
}

// Premultiplied window pixels, cut to the rounded rect.
@fragment fn fs_window(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let local = p.xy - w.origin;
    let color = textureLoad(tex, vec2<i32>(floor(local)), 0);
    return color * (clamp(0.5 - rounded(local), 0.0, 1.0) * w.window_opacity);
}

// The window's alpha inside its corners, DOWN x DOWN pixels to a texel.
@fragment fn fs_mask(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let base = floor(p.xy) * DOWN - vec2(w.pad);
    var sum = 0.0;
    for (var y = 0; y < 4; y++) {
        for (var x = 0; x < 4; x++) {
            let q = base + vec2(f32(x), f32(y));
            if all(q >= vec2(0.0)) && all(q < w.size) {
                sum += textureLoad(tex, vec2<i32>(q), 0).a * clamp(0.5 - rounded(q + 0.5), 0.0, 1.0);
            }
        }
    }
    return vec4(sum / 16.0, 0.0, 0.0, 1.0);
}

fn blur(p: vec2<f32>, axis: vec2<i32>) -> vec4<f32> {
    let c = vec2<i32>(p);
    let dims = vec2<i32>(textureDimensions(tex));
    let sigma = max(w.sigma, 0.5);
    let r = i32(ceil(sigma * 3.0));
    var sum = 0.0;
    var total = 0.0;
    for (var k = -r; k <= r; k++) {
        let q = c + axis * k;
        let weight = exp(-f32(k * k) / (2.0 * sigma * sigma));
        total += weight;
        if all(q >= vec2(0)) && all(q < dims) {
            sum += weight * textureLoad(tex, q, 0).r;
        }
    }
    return vec4(sum / total, 0.0, 0.0, 1.0);
}
@fragment fn fs_blur_x(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> { return blur(p.xy, vec2(1, 0)); }
@fragment fn fs_blur_y(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> { return blur(p.xy, vec2(0, 1)); }

@fragment fn fs_shadow(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let m = (p.xy - w.origin - w.shadow_offset + vec2(w.pad)) / DOWN;
    let a = textureSample(tex, samp, m / w.mask_size).r * w.opacity;
    return vec4(0.0, 0.0, 0.0, a);
}
"#;

const MASK_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R16Float;

/// Output texture for `--desktop` compositing, exposing both linear (`Rgba8UnormSrgb`) and
/// non-sRGB (`Rgba8Unorm`) views over the same underlying sRGB-encoded bytes so each window
/// composites in the blend space it was rendered into.
pub(super) struct Target {
    texture: wgpu::Texture,
    /// Linear-light `Rgba8UnormSrgb` view (backdrop, shadows, linear windows, and overlays).
    pub(super) view: wgpu::TextureView,
    /// Non-sRGB `Rgba8Unorm` alias view for premultiplied sRGB window compositing.
    pub(super) srgb_view: wgpu::TextureView,
}

impl Target {
    pub(super) fn new(device: &wgpu::Device, width: u32, height: u32) -> Target {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("desktop target"),
            size: wgpu::Extent3d { width: width.max(1), height: height.max(1), depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2,
            format: OFFSCREEN_FORMAT_LINEAR,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[OFFSCREEN_FORMAT],
        });
        let view = texture.create_view(&Default::default());
        let srgb_view = texture.create_view(&wgpu::TextureViewDescriptor {
            format: Some(OFFSCREEN_FORMAT),
            ..Default::default()
        });
        Target { texture, view, srgb_view }
    }

    pub(super) fn texture(&self) -> &wgpu::Texture { &self.texture }
}

#[derive(Clone, Copy)]
enum DrawOp<'a> {
    Backdrop,
    Shadow(&'a wgpu::BindGroup),
    Window(&'a Slot, bool),
}

impl DrawOp<'_> {
    #[inline]
    fn is_srgb(self) -> bool { matches!(self, Self::Window(_, true)) }
}

/// The backdrop and the pipelines that draw windows and their shadows over it.
pub(super) struct Composite {
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    backdrop: wgpu::BindGroup,
    full: wgpu::RenderPipeline,
    window: wgpu::RenderPipeline,
    window_srgb: wgpu::RenderPipeline,
    shadow: wgpu::RenderPipeline,
    mask: wgpu::RenderPipeline,
    blur: [wgpu::RenderPipeline; 2],
}

impl Composite {
    pub(super) fn try_new(gpu: &Gpu, backdrop: &Path, size: (u32, u32)) -> Result<Composite, String> {
        let device = &gpu.device;
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("desktop"), source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let fragment = wgpu::ShaderStages::FRAGMENT;
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("desktop"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0, visibility: wgpu::ShaderStages::VERTEX | fragment, count: None,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1, visibility: fragment, count: None,
                    ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                },
                wgpu::BindGroupLayoutEntry { binding: 2, visibility: fragment, count: None, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering) },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("desktop"), bind_group_layouts: &[Some(&layout)], immediate_size: 0,
        });
        let pipeline = |vs: &str, fs: &str, format: wgpu::TextureFormat, blend: Option<wgpu::BlendState>| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(fs), layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState { module: &shader, entry_point: Some(vs), compilation_options: Default::default(), buffers: &[] },
                primitive: Default::default(), depth_stencil: None, multisample: Default::default(),
                fragment: Some(wgpu::FragmentState { module: &shader, entry_point: Some(fs), compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState { format, blend, write_mask: wgpu::ColorWrites::ALL })] }),
                multiview_mask: None, cache: None,
            })
        };
        let over = Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING);
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("desktop shadow"), mag_filter: wgpu::FilterMode::Linear, min_filter: wgpu::FilterMode::Linear, ..Default::default()
        });
        let pixels = fit_backdrop(backdrop, size)?;
        let (texture, view) = new_texture(device, "desktop backdrop", size, OFFSCREEN_FORMAT_LINEAR, wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST);
        gpu.queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            &pixels,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(size.0 * 4), rows_per_image: Some(size.1) },
            wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        );
        let uniform = uniform_buffer(device);
        let backdrop = bind(device, &layout, &uniform, &view, &sampler);
        Ok(Composite {
            full: pipeline("vs_full", "fs_backdrop", OFFSCREEN_FORMAT_LINEAR, None),
            window: pipeline("vs_window", "fs_window", OFFSCREEN_FORMAT_LINEAR, over),
            window_srgb: pipeline("vs_window", "fs_window", OFFSCREEN_FORMAT, over),
            shadow: pipeline("vs_shadow", "fs_shadow", OFFSCREEN_FORMAT_LINEAR, over),
            mask: pipeline("vs_full", "fs_mask", MASK_FORMAT, None),
            blur: [pipeline("vs_full", "fs_blur_x", MASK_FORMAT, None), pipeline("vs_full", "fs_blur_y", MASK_FORMAT, None)],
            layout, sampler, backdrop,
        })
    }

    /// The backdrop, then each window's shadow and pixels, bottom first.
    ///
    /// Windows rendered with `srgb_blend == true` hold gamma-encoded premultiplied texels, so they
    /// read through `slot.window_srgb` (`Rgba8Unorm`) and blend directly into `target.srgb_view`.
    /// Linear windows (`srgb_blend == false`) stay on the `Rgba8UnormSrgb` view and target.
    pub(super) fn draw<'a>(
        &self,
        enc: &mut wgpu::CommandEncoder,
        target: &Target,
        windows: impl Iterator<Item = (&'a Slot, bool, bool)> + Clone,
    ) {
        for (slot, _, srgb) in windows.clone().filter(|(_, shadow, _)| *shadow) {
            let source = if srgb { &slot.window_srgb } else { &slot.window };
            let passes = [(&self.mask, source, 0), (&self.blur[0], &slot.masks[0].2, 1), (&self.blur[1], &slot.masks[1].2, 0)];
            for (pipeline, source, into) in passes {
                let mut pass = begin(enc, &slot.masks[into].1, wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT));
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, source, &[]);
                pass.draw(0..3, 0..1);
            }
        }
        let mut ops = Vec::with_capacity(1 + windows.size_hint().0 * 2);
        ops.push(DrawOp::Backdrop);
        for (slot, shadow, srgb) in windows {
            if shadow {
                ops.push(DrawOp::Shadow(&slot.masks[0].2));
            }
            ops.push(DrawOp::Window(slot, srgb));
        }
        let mut i = 0;
        while i < ops.len() {
            let srgb = ops[i].is_srgb();
            let load = if i == 0 { wgpu::LoadOp::Clear(wgpu::Color::BLACK) } else { wgpu::LoadOp::Load };
            let view = if srgb { &target.srgb_view } else { &target.view };
            let mut pass = begin(enc, view, load);
            while i < ops.len() && ops[i].is_srgb() == srgb {
                match ops[i] {
                    DrawOp::Backdrop => {
                        pass.set_pipeline(&self.full);
                        pass.set_bind_group(0, &self.backdrop, &[]);
                        pass.draw(0..3, 0..1);
                    }
                    DrawOp::Shadow(mask) => {
                        pass.set_pipeline(&self.shadow);
                        pass.set_bind_group(0, mask, &[]);
                        pass.draw(0..6, 0..1);
                    }
                    DrawOp::Window(slot, false) => {
                        pass.set_pipeline(&self.window);
                        pass.set_bind_group(0, &slot.window, &[]);
                        pass.draw(0..6, 0..1);
                    }
                    DrawOp::Window(slot, true) => {
                        pass.set_pipeline(&self.window_srgb);
                        pass.set_bind_group(0, &slot.window_srgb, &[]);
                        pass.draw(0..6, 0..1);
                    }
                }
                i += 1;
            }
        }
    }
}

/// One window's texture, its shadow masks and what binds them.
pub(crate) struct Slot {
    pub(super) px: (u32, u32),
    pub(super) view: wgpu::TextureView,
    pub(super) srgb_blend_view: wgpu::TextureView,
    texture: wgpu::Texture,
    /// Ping-pong masks: texture, view, and a bind group that reads it.
    masks: [(wgpu::Texture, wgpu::TextureView, wgpu::BindGroup); 2],
    pub(super) mask: (u32, u32),
    pub(super) pad: u32,
    uniform: wgpu::Buffer,
    window: wgpu::BindGroup,
    window_srgb: wgpu::BindGroup,
}

impl Slot {
    pub(super) fn new(device: &wgpu::Device, comp: &Composite, px: (u32, u32), scale: f32) -> Slot {
        let usage = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC;
        let non_srgb = OFFSCREEN_FORMAT;
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("desktop window"),
            size: wgpu::Extent3d { width: px.0.max(1), height: px.1.max(1), depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2,
            format: OFFSCREEN_FORMAT_LINEAR, usage, view_formats: &[non_srgb],
        });
        let view = texture.create_view(&Default::default());
        let srgb_blend_view = texture.create_view(&wgpu::TextureViewDescriptor {
            format: Some(non_srgb),
            ..Default::default()
        });
        // Room for the key window's blur, whole mask texels on each side.
        let pad = ((KEY_SHADOW.0 * scale * 3.0) / DOWN as f32).ceil() as u32 * DOWN;
        let mask = ((px.0 + 2 * pad).div_ceil(DOWN), (px.1 + 2 * pad).div_ceil(DOWN));
        let uniform = uniform_buffer(device);
        let masks = [0, 1].map(|_| {
            let (t, v) = new_texture(device, "desktop shadow", mask, MASK_FORMAT, usage);
            let b = bind(device, &comp.layout, &uniform, &v, &comp.sampler);
            (t, v, b)
        });
        let window = bind(device, &comp.layout, &uniform, &view, &comp.sampler);
        let window_srgb = bind(device, &comp.layout, &uniform, &srgb_blend_view, &comp.sampler);
        Slot { px, view, srgb_blend_view, texture, masks, mask, pad, uniform, window, window_srgb }
    }

    pub(super) fn texture(&self) -> &wgpu::Texture { &self.texture }

    pub(super) fn write(&self, queue: &wgpu::Queue, uniform: Uniform) {
        queue.write_buffer(&self.uniform, 0, bytemuck::bytes_of(&uniform));
    }
}

fn begin<'e>(enc: &'e mut wgpu::CommandEncoder, view: &wgpu::TextureView, load: wgpu::LoadOp<wgpu::Color>) -> wgpu::RenderPass<'e> {
    enc.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("desktop"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view, depth_slice: None, resolve_target: None, ops: wgpu::Operations { load, store: wgpu::StoreOp::Store },
        })],
        depth_stencil_attachment: None, timestamp_writes: None, occlusion_query_set: None, multiview_mask: None,
    })
}

fn new_texture(device: &wgpu::Device, label: &str, size: (u32, u32), format: wgpu::TextureFormat, usage: wgpu::TextureUsages) -> (wgpu::Texture, wgpu::TextureView) {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label), size: wgpu::Extent3d { width: size.0.max(1), height: size.1.max(1), depth_or_array_layers: 1 },
        mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format, usage, view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    (texture, view)
}

fn uniform_buffer(device: &wgpu::Device) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("desktop window"), size: std::mem::size_of::<Uniform>() as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false,
    })
}

fn bind(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, uniform: &wgpu::Buffer, view: &wgpu::TextureView, sampler: &wgpu::Sampler) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("desktop"), layout,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(view) },
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(sampler) },
        ],
    })
}

/// The backdrop scaled to cover `size` pixels, centred and cropped, as opaque sRGB RGBA.
#[cfg(not(feature = "png"))]
pub(super) fn fit_backdrop(path: &Path, _size: (u32, u32)) -> Result<Vec<u8>, String> {
    Err(backdrop_error(path, &"desktop backdrop images require rune's `png` feature"))
}

/// `"<path>: <detail>"` for a backdrop that can't be used, outlined off `fit_backdrop`'s
/// success path.
#[cold]
#[inline(never)]
fn backdrop_error(path: &Path, detail: &dyn std::fmt::Display) -> String {
    format!("{}: {detail}", path.display())
}

/// The backdrop scaled to cover `size` pixels, centred and cropped, as opaque sRGB RGBA.
#[cfg(feature = "png")]
pub(super) fn fit_backdrop(path: &Path, (w, h): (u32, u32)) -> Result<Vec<u8>, String> {
    use std::io::Read as _;
    const HEADER_PROBE_BYTES: usize = 256 * 1024;
    if w == 0 || h == 0 {
        return Err(backdrop_error(path, &"empty backdrop output size"));
    }
    let mut file = std::fs::File::open(path).map_err(|e| backdrop_error(path, &e))?;
    let mut bytes = Vec::new();
    file.by_ref()
        .take(HEADER_PROBE_BYTES as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| backdrop_error(path, &e))?;
    let probe_limits = crate::image::ImageLimits::new()
        .with_max_source_side(u32::MAX)
        .with_max_source_pixels(u64::MAX)
        .with_max_source_alloc(u64::MAX);
    let info = match crate::image::probe_raster(&bytes, probe_limits) {
        Ok(info) => info,
        Err(_) if bytes.len() == HEADER_PROBE_BYTES => {
            file.read_to_end(&mut bytes).map_err(|e| backdrop_error(path, &e))?;
            crate::image::probe_raster(&bytes, probe_limits).map_err(|e| backdrop_error(path, &e))?
        }
        Err(e) => return Err(backdrop_error(path, &e)),
    };
    let [iw, ih] = info.encoded_size;
    if iw.max(ih) > MAX_BACKDROP {
        return Err(backdrop_error(path, &format_args!("{iw}x{ih} pixels; a backdrop is at most {MAX_BACKDROP} pixels a side")));
    }
    file.read_to_end(&mut bytes).map_err(|e| backdrop_error(path, &e))?;
    let decoded = crate::image::png_rgba8(&bytes).map_err(|e| backdrop_error(path, &e))?;
    let (iw, ih) = decoded.dimensions();
    // The centred part of the source with the output's aspect, then scaled to the output.
    let (cw, ch) = if u64::from(iw) * u64::from(h) > u64::from(ih) * u64::from(w) {
        (((f64::from(ih) * f64::from(w) / f64::from(h)).round() as u32).clamp(1, iw), ih)
    } else {
        (iw, ((f64::from(iw) * f64::from(h) / f64::from(w)).round() as u32).clamp(1, ih))
    };
    let cropped = if (cw, ch) == (iw, ih) {
        decoded.into_raw()
    } else {
        let raw = decoded.as_raw();
        let x0 = ((iw - cw) / 2) as usize;
        let y0 = ((ih - ch) / 2) as usize;
        let src_stride = (iw as usize) * 4;
        let row_bytes = (cw as usize) * 4;
        let mut buf = Vec::with_capacity(row_bytes * (ch as usize));
        for y in 0..ch as usize {
            let start = (y0 + y) * src_stride + x0 * 4;
            buf.extend_from_slice(&raw[start..start + row_bytes]);
        }
        buf
    };
    let resized = if (cw, ch) == (w, h) {
        cropped
    } else {
        crate::platform::app_icon::resize::resize_icon_rgba(cw, ch, &cropped, w, h)
    };
    let len = (w as usize).checked_mul(h as usize).and_then(|n| n.checked_mul(4)).ok_or_else(|| format!("{w}x{h} pixels is too large"))?;
    let mut out = Vec::with_capacity(len);
    for &[r, g, b, a] in resized.as_chunks::<4>().0 {
        if a == 255 {
            out.extend([r, g, b, 255]);
        } else if a == 0 {
            out.extend([0, 0, 0, 255]);
        } else {
            let alpha = f32::from(a) / 255.0;
            let over = |c: u8| (crate::color::srgb_encode(crate::color::srgb_decode(f32::from(c) / 255.0) * alpha) * 255.0).round() as u8;
            out.extend([over(r), over(g), over(b), 255]);
        }
    }
    Ok(out)
}

/// `size` points at `scale` in whole pixels, when a texture of at most `max` a side holds them.
pub(super) fn pixels(size: (f32, f32), scale: f32, max: u32) -> Option<(u32, u32)> {
    let side = |v: f32| {
        let px = (v * scale).round();
        (px >= 1.0 && px <= max as f32).then_some(px as u32)
    };
    Some((side(size.0)?, side(size.1)?))
}

