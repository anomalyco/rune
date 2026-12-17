//! Headless offscreen `wgpu` pipeline for the experimental `banded.wgsl` triangle shader
//! and raw byte-level pixel diff comparator (8-bit UNORM and 16-bit float targets).

use std::mem::size_of;

use rune::render::{CLIP_WGSL, Instance, Offscreen};
use rune::wgpu;

const BANDED_WGSL: &str = include_str!("banded.wgsl");

const INSTANCE_ATTRS: [wgpu::VertexAttribute; 8] = wgpu::vertex_attr_array![
    0 => Float32x4,
    1 => Float32x4,
    2 => Float32x4,
    3 => Float32x4,
    4 => Float32x4,
    5 => Float32x4,
    6 => Float32x4,
    7 => Uint32x4
];

#[repr(C)]
#[derive(Clone, Copy)]
struct BandedGlobals {
    viewport: [f32; 2],
    pad: [f32; 2],
    flags: [f32; 4],
}

impl BandedGlobals {
    #[inline]
    const fn to_floats(&self) -> [f32; 8] {
        [
            self.viewport[0], self.viewport[1], self.pad[0], self.pad[1],
            self.flags[0], self.flags[1], self.flags[2], self.flags[3],
        ]
    }
}

/// Standalone offscreen pipeline for `banded.wgsl` + `rune::render::CLIP_WGSL`.
pub struct BandedPipeline {
    format: wgpu::TextureFormat,
    pipeline: wgpu::RenderPipeline,
    globals_buf: wgpu::Buffer,
    proj_buf: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
}

impl BandedPipeline {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let wgsl = format!("{CLIP_WGSL}\n{BANDED_WGSL}");
        wgpu::register_wgsl_compiler();
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("experimental banded gradient triangle"),
            source: wgpu::ShaderSource::Wgsl(wgsl.into()),
        });

        let uniform = wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("banded gradient bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: uniform,
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: uniform,
                    count: None,
                },
            ],
        });
        let layouts = [Some(&bgl)];
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("banded gradient layout"),
            bind_group_layouts: &layouts,
            immediate_size: 0,
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("banded gradient pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: size_of::<Instance>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &INSTANCE_ATTRS,
                })],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });

        let globals_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("banded globals"),
            size: size_of::<BandedGlobals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let proj_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("banded projection"),
            size: size_of::<[f32; 4]>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("banded bind group"),
            layout: &bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: globals_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: proj_buf.as_entire_binding() },
            ],
        });

        Self { format, pipeline, globals_buf, proj_buf, bind_group }
    }

    /// Renders `instances` into a fresh `Offscreen` target and returns tightly packed raw bytes.
    pub fn render(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        size: (u32, u32),
        clear: [f32; 4],
        srgb_blend: bool,
        fade_stops: [f32; 2],
        instances: &[Instance],
    ) -> Vec<u8> {
        let target = Offscreen::with_format(device, size.0, size.1, self.format);
        let byte_source = srgb_blend
            && matches!(self.format, wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Bgra8Unorm);
        let globals = BandedGlobals {
            viewport: [size.0 as f32, size.1 as f32],
            pad: [0.0; 2],
            flags: [f32::from(u8::from(srgb_blend)), f32::from(u8::from(byte_source)), fade_stops[0], fade_stops[1]],
        };
        let proj = [0.0f32; 4];
        queue.write_buffer(&self.globals_buf, 0, bytemuck::bytes_of(&globals.to_floats()));
        queue.write_buffer(&self.proj_buf, 0, bytemuck::bytes_of(&proj));

        let inst_buf = if instances.is_empty() {
            None
        } else {
            let bytes = bytemuck::cast_slice(instances);
            let buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("banded instances"),
                size: bytes.len() as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            queue.write_buffer(&buf, 0, bytes);
            Some(buf)
        };

        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let clear_color = wgpu::Color {
                r: f64::from(clear[0]),
                g: f64::from(clear[1]),
                b: f64::from(clear[2]),
                a: f64::from(clear[3]),
            };
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("banded gradient pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(clear_color),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            if let Some(buf) = &inst_buf {
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, &self.bind_group, &[]);
                pass.set_vertex_buffer(0, buf.slice(..));
                pass.draw(0..4, 0..instances.len() as u32);
            }
        }
        target.copy(&mut encoder);
        queue.submit(Some(encoder.finish()));
        target.read(device)
    }
}

/// Exact raw target-byte comparison summary.
#[derive(Clone, Debug)]
pub struct PixelDiff {
    pub diff_bytes: usize,
    pub diff_pixels: usize,
    pub max_u8_delta: u8,
    pub max_f32_delta: f32,
    pub first_diff: Option<FirstDiff>,
}

/// First differing pixel coordinates and raw values for diagnostics.
#[derive(Clone, Debug)]
pub struct FirstDiff {
    pub x: u32,
    pub y: u32,
    pub reference: String,
    pub candidate: String,
}

fn f16_bits_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits & 0x8000) << 16;
    let exp = u32::from((bits >> 10) & 0x1F);
    let mant = u32::from(bits & 0x03FF);
    let out_bits = if exp == 0 {
        if mant == 0 {
            sign
        } else {
            sign | ((mant as f32) * (1.0 / 16_777_216.0)).to_bits()
        }
    } else if exp == 31 {
        sign | 0x7F80_0000 | (mant << 13) | if mant != 0 { 0x0040_0000 } else { 0 }
    } else {
        sign | ((exp + 112) << 23) | (mant << 13)
    };
    f32::from_bits(out_bits)
}

fn format_f16_px(px: &[u8]) -> String {
    let c = |i: usize| f16_bits_to_f32(u16::from_le_bytes([px[i], px[i + 1]]));
    format!("[{:.5}, {:.5}, {:.5}, {:.5}]", c(0), c(2), c(4), c(6))
}

/// Compares two tightly packed offscreen targets byte-for-byte.
pub fn diff_raw_bytes(
    reference: &[u8],
    candidate: &[u8],
    width: u32,
    format: wgpu::TextureFormat,
) -> PixelDiff {
    assert_eq!(reference.len(), candidate.len(), "offscreen readback byte length mismatch");
    let bpp = if format == wgpu::TextureFormat::Rgba16Float { 8usize } else { 4usize };
    let mut diff_bytes = 0usize;
    let mut diff_pixels = 0usize;
    let mut max_u8_delta = 0u8;
    let mut max_f32_delta = 0.0f32;
    let mut first_diff = None;

    for (px_idx, (r_px, c_px)) in reference.chunks_exact(bpp).zip(candidate.chunks_exact(bpp)).enumerate() {
        let mut px_diff = false;
        for (&rb, &cb) in r_px.iter().zip(c_px.iter()) {
            if rb != cb {
                diff_bytes += 1;
                px_diff = true;
            }
            if bpp == 4 {
                max_u8_delta = max_u8_delta.max(rb.abs_diff(cb));
            }
        }
        if bpp == 8 && px_diff {
            for ch in 0..4 {
                let ra = f16_bits_to_f32(u16::from_le_bytes([r_px[ch * 2], r_px[ch * 2 + 1]]));
                let ca = f16_bits_to_f32(u16::from_le_bytes([c_px[ch * 2], c_px[ch * 2 + 1]]));
                max_f32_delta = max_f32_delta.max((ra - ca).abs());
            }
        }
        if px_diff {
            diff_pixels += 1;
            if first_diff.is_none() {
                let x = (px_idx as u32) % width;
                let y = (px_idx as u32) / width;
                let (ref_s, cand_s) = if bpp == 8 {
                    (format_f16_px(r_px), format_f16_px(c_px))
                } else {
                    (format!("{r_px:?}"), format!("{c_px:?}"))
                };
                first_diff = Some(FirstDiff { x, y, reference: ref_s, candidate: cand_s });
            }
        }
    }

    PixelDiff { diff_bytes, diff_pixels, max_u8_delta, max_f32_delta, first_diff }
}