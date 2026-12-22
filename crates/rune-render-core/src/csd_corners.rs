//! Clearing the corners a Wayland client-side frame leaves outside its rounded window.
//!
//! Under Rune's Linux/Wayland client-side frame, floating windows round all four corners
//! while maximizing, tiling, or entering full screen squares them. This pass fades the pixels
//! outside the arc at all four corners so the surface composites them transparently.
//!
//! The fade multiplies whatever the app drew there, so it assumes the content is opaque in the four
//! corner squares: Rune's root fill is (an app's window is opaque unless it asked to be
//! translucent, and then its own alpha fades with the corners rather than behind them). A pixel the
//! arc crosses keeps its colour and loses the same share of its alpha, which is the frame's ring's
//! own antialiasing, so the two meet without a seam. On the sRGB view `srgb_blend(false)` draws
//! into, the one-pixel fade's encoded colour can sit a step above what its alpha alone would say:
//! the blend is linear while the stored value is encoded, the same rounding Rune's own blending
//! takes there.

/// A pipeline that fades out what is outside a rounded corner's arc, and leaves everything inside
/// it. It multiplies the target by the arc's coverage, so a pixel the arc crosses keeps exactly its
/// share of the frame's antialiased ring: no jagged seam between them. Only each corner's square is
/// drawn at all, and every other pixel of the target keeps what it had.
///
/// The multiply is a blend, and a blend into an sRGB view happens in linear light — the hardware
/// decodes the stored pixels, blends, and encodes the result — which is the space Rune's own
/// blending there works in. The linear view `srgb_blend(true)` draws into needs no conversion at
/// all, so the fade is the same on both; a fully faded pixel is clear either way.
pub struct CsdCorners {
    pipeline: rune_gpu::RenderPipeline,
    format: rune_gpu::TextureFormat,
    vertices: rune_staging::OwnedBuffer,
    /// The radius, in device pixels, and target size `vertices` were written for.
    prepared: Option<(f32, (u32, u32))>,
}

impl CsdCorners {
    pub fn new(device: &rune_gpu::Device, format: rune_gpu::TextureFormat) -> Self {
        // A vertex is its clip-space position, its corner arc's centre in device pixels, and the
        // arc's radius.
        let vertex = std::mem::size_of::<f32>() as rune_gpu::BufferAddress;
        let stride = 5 * vertex;
        let cache = super::pipelines::cache::for_device(device);
        let pipeline = cache
            .as_ref()
            .and_then(|c| c.get_csd_corners(format))
            .unwrap_or_else(|| {
                let shader = cache
                    .as_ref()
                    .and_then(|c| c.get_csd_corners_shader())
                    .unwrap_or_else(|| {
                        #[cfg(not(target_arch = "wasm32"))]
                        let shader = crate::dxbc::shader_from_wgsl(
                            device,
                            Some("rounded corners"),
                            r#"
// `centre` is the corner arc's centre in device pixels, flat across the corner's square, and
// `radius` is the arc's radius in device pixels, so the fade is one pixel wide whatever the scale.
// Measuring from `@builtin(position).xy` uses the rasterizer's exact pixel centre instead of an
// interpolated quad coordinate that can drift by subpixel ULPs on D3D12.
struct Vertex {
    @builtin(position) at: vec4<f32>,
    @location(0) @interpolate(flat) centre: vec2<f32>,
    @location(1) @interpolate(flat) radius: f32,
};

@vertex fn vs(@location(0) at: vec2<f32>, @location(1) centre: vec2<f32>, @location(2) radius: f32) -> Vertex {
    return Vertex(vec4(at, 0.0, 1.0), centre, radius);
}

@fragment fn fs(frag: Vertex) -> @location(0) vec4<f32> {
    // How much of this pixel the arc leaves: one inside the content's corner, none outside it, and
    // a pixel's width of fade across the arc itself. `a` is what is cleared, so the target is
    // multiplied by `1 - a`.
    let distance = length(frag.at.xy - frag.centre);
    let outside = smoothstep(frag.radius - 0.5, frag.radius + 0.5, distance);
    if outside <= 0.0 {
        discard;
    }
    return vec4(0.0, 0.0, 0.0, outside);
}
"#,
                        );
                        // Keep below the verbatim `r#"` arm so `split_once` extractors read the raw shader.
                        #[cfg(target_arch = "wasm32")]
                        let shader = crate::dxbc::shader_from_wgsl(
                            device,
                            Some("rounded corners"),
                            "struct Vertex{@builtin(position)at:vec4<f32>,@location(0)@interpolate(flat)centre:vec2<f32>,@location(1)@interpolate(flat)radius:f32,};@vertex fn vs(@location(0)at:vec2<f32>,@location(1)centre:vec2<f32>,@location(2)radius:f32)->Vertex{return Vertex(vec4(at,0.0,1.0),centre,radius);}@fragment fn fs(frag:Vertex)->@location(0)vec4<f32>{let distance=length(frag.at.xy-frag.centre);let outside=smoothstep(frag.radius-0.5,frag.radius+0.5,distance);if outside<=0.0{discard;}return vec4(0.0,0.0,0.0,outside);}",
                        );
                        if let Some(c) = &cache {
                            c.put_csd_corners_shader(shader.clone());
                        }
                        shader
                    });
                let pipeline_layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
                    label: Some("rounded corners"),
                    bind_group_layouts: &[],
                    immediate_size: 0,
                });
                let pipeline_cache = super::pipelines::cache::borrow_pipeline_cache(device);
                let pipeline = crate::dxbc::create_render_pipeline_with_shader(
                    device,
                    &shader,
                    false,
                    &crate::dxbc::RenderPipelineSpec {
                        label: Some("rounded corners"),
                        layout: Some(&pipeline_layout),
                        vertex_entry: Some("vs"),
                        vertex_buffers: &[Some(rune_gpu::VertexBufferLayout {
                            array_stride: stride,
                            step_mode: rune_gpu::VertexStepMode::Vertex,
                            attributes: &[
                                rune_gpu::VertexAttribute { format: rune_gpu::VertexFormat::Float32x2, offset: 0, shader_location: 0 },
                                rune_gpu::VertexAttribute { format: rune_gpu::VertexFormat::Float32x2, offset: 2 * vertex, shader_location: 1 },
                                rune_gpu::VertexAttribute { format: rune_gpu::VertexFormat::Float32, offset: 4 * vertex, shader_location: 2 },
                            ],
                        })],
                        primitive: Default::default(),
                        fragment_entry: Some("fs"),
                        fragment_constants: &[],
                        targets: &[Some(rune_gpu::ColorTargetState {
                            format,
                            // The target's colour and alpha both times the arc's coverage: what the
                            // fragment keeps, and nothing where it is outside the arc.
                            blend: Some(rune_gpu::BlendState {
                                color: rune_gpu::BlendComponent {
                                    src_factor: rune_gpu::BlendFactor::Zero,
                                    dst_factor: rune_gpu::BlendFactor::OneMinusSrcAlpha,
                                    operation: rune_gpu::BlendOperation::Add,
                                },
                                alpha: rune_gpu::BlendComponent {
                                    src_factor: rune_gpu::BlendFactor::Zero,
                                    dst_factor: rune_gpu::BlendFactor::OneMinusSrcAlpha,
                                    operation: rune_gpu::BlendOperation::Add,
                                },
                            }),
                            write_mask: rune_gpu::ColorWrites::ALL,
                        })],
                        cache: pipeline_cache.as_deref(),
                    },
                );
                super::pipelines::cache::note_pipeline_compiled(device);
                if let Some(c) = &cache {
                    c.put_csd_corners(format, pipeline.clone());
                }
                pipeline
            });
        let vertices = rune_staging::OwnedBuffer::from(device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("rounded corners"),
            // Four corners, two triangles each, five values a vertex.
            size: 24 * stride,
            usage: rune_gpu::BufferUsages::VERTEX | rune_gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        }));
        Self { pipeline, format, vertices, prepared: None }
    }

    /// The format it draws into: a surface that changed its format needs another pass.
    pub fn format(&self) -> rune_gpu::TextureFormat { self.format }

    /// Whether it already clears `size` with arcs of `radius` device pixels.
    pub fn is_prepared_for(&self, size: (u32, u32), radius: f32) -> bool { self.prepared == Some((radius, size)) }

    /// Writes all four corner squares of a `size` target, whose arcs have `radius` device
    /// pixels. A radius of zero draws nothing: production never asks for one (`window::surface::corners`).
    pub fn prepare(&mut self, queue: &rune_gpu::Queue, size: (u32, u32), radius: f32) {
        if self.is_prepared_for(size, radius) || radius <= 0. { return; }
        let (width, height) = (size.0.max(1) as f32, size.1.max(1) as f32);
        let r = radius.min(width * 0.5).min(height * 0.5);
        // Four corners, six vertices each, five values a vertex: a fixed stack array, no heap.
        let mut vertices = [0.0f32; 24 * 5];
        let mut slots = vertices.as_chunks_mut::<5>().0.iter_mut();
        // Each corner's square runs from the arc's centre out to the window's edges, a radius
        // either way: top-left, top-right, bottom-left, bottom-right.
        for (centre, sx, sy) in [
            ((r, r), -1.0, -1.0),
            ((width - r, r), 1.0, -1.0),
            ((r, height - r), -1.0, 1.0),
            ((width - r, height - r), 1.0, 1.0),
        ] {
            for (u, v) in [(0., 0.), (1., 0.), (0., 1.), (1., 0.), (1., 1.), (0., 1.)] {
                let (x, y) = (centre.0 + sx * u * r, centre.1 + sy * v * r);
                if let Some(slot) = slots.next() {
                    *slot = [
                        x / width * 2.0 - 1.0,
                        1.0 - y / height * 2.0,
                        centre.0,
                        centre.1,
                        r,
                    ];
                }
            }
        }
        queue.write_buffer(&self.vertices, 0, bytemuck::cast_slice(vertices.as_slice()));
        self.prepared = Some((radius, size));
    }

    /// Whether `prepare` has populated vertex data so `draw` / `draw_timed` will open a pass.
    #[inline]
    pub fn is_prepared(&self) -> bool {
        self.prepared.is_some()
    }

    /// Fades out what lies outside the arcs, leaving every other pixel of `target` as it was
    /// drawn: it is a premultiplied composition, before a straight-alpha surface converts it.
    pub fn draw(&self, encoder: &mut rune_gpu::CommandEncoder, target: &rune_gpu::TextureView) {
        self.draw_timed(encoder, target, None);
    }

    /// Like [`Self::draw`], attaching optional render-pass GPU timestamp writes.
    pub fn draw_timed(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        target: &rune_gpu::TextureView,
        timestamp_writes: Option<rune_gpu::RenderPassTimestampWrites<'_>>,
    ) {
        if self.prepared.is_none() {
            return;
        }
        let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: Some("rounded corners"),
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Load, store: rune_gpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_vertex_buffer(0, self.vertices.slice(..));
        pass.draw(0..24, 0..1);
    }
}
