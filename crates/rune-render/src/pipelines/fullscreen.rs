//! The render-pipeline descriptor every fullscreen pass shares: one vertex/fragment shader pair,
//! a fullscreen triangle with no vertex input by default, and one colour target with no blending.
//! Partial-damage blits and clears, the straight-alpha pass, layer and backdrop blurs, and the
//! atlas fill differ only in the pieces [`FullscreenPipeline`] exposes.

enum FullscreenShaders<'a> {
    Raw {
        vertex: &'a wgpu::ShaderModule,
        fragment: &'a wgpu::ShaderModule,
    },
    Tracked {
        vertex: &'a crate::dxbc::TrackedShader,
        fragment: &'a crate::dxbc::TrackedShader,
    },
}

/// One fullscreen pass's inputs. [`FullscreenPipeline::new`] takes the common shape
/// (`vs`/`fs`, no vertex input, no blend, no shader constants); the setters override the few
/// passes that draw the uber shader's vertices or add a blend.
pub struct FullscreenPipeline<'a> {
    label: &'a str,
    layout: &'a wgpu::PipelineLayout,
    shaders: FullscreenShaders<'a>,
    vertex_entry: &'a str,
    fragment_entry: &'a str,
    format: wgpu::TextureFormat,
    primitive: wgpu::PrimitiveState,
    vertex_buffers: &'a [Option<wgpu::VertexBufferLayout<'a>>],
    blend: Option<wgpu::BlendState>,
    constants: &'a [(&'a str, f64)],
}

impl<'a> FullscreenPipeline<'a> {
    pub fn new(
        label: &'a str,
        layout: &'a wgpu::PipelineLayout,
        vertex: &'a wgpu::ShaderModule,
        fragment: &'a wgpu::ShaderModule,
        format: wgpu::TextureFormat,
    ) -> Self {
        Self::with_shaders(label, layout, FullscreenShaders::Raw { vertex, fragment }, format)
    }

    pub(crate) fn tracked(
        label: &'a str,
        layout: &'a wgpu::PipelineLayout,
        shader: &'a crate::dxbc::TrackedShader,
        format: wgpu::TextureFormat,
    ) -> Self {
        Self::with_shaders(
            label,
            layout,
            FullscreenShaders::Tracked { vertex: shader, fragment: shader },
            format,
        )
    }

    pub(crate) fn shaders(
        label: &'a str,
        layout: &'a wgpu::PipelineLayout,
        shaders: &'a crate::dxbc::Shaders,
        format: wgpu::TextureFormat,
    ) -> Self {
        Self::with_shaders(
            label,
            layout,
            FullscreenShaders::Tracked { vertex: &shaders.vertex, fragment: &shaders.fragment },
            format,
        )
    }

    fn with_shaders(
        label: &'a str,
        layout: &'a wgpu::PipelineLayout,
        shaders: FullscreenShaders<'a>,
        format: wgpu::TextureFormat,
    ) -> Self {
        Self {
            label,
            layout,
            shaders,
            vertex_entry: "vs",
            fragment_entry: "fs",
            format,
            primitive: Default::default(),
            vertex_buffers: &[],
            blend: None,
            constants: &[],
        }
    }

    pub fn fragment_entry(mut self, entry: &'a str) -> Self {
        self.fragment_entry = entry;
        self
    }

    /// Draw the uber shader's instanced vertices instead of a clip-space triangle.
    pub fn uber(mut self, buffers: &'a [Option<wgpu::VertexBufferLayout<'a>>], primitive: wgpu::PrimitiveState) -> Self {
        self.vertex_buffers = buffers;
        self.primitive = primitive;
        self
    }

    pub fn blend(mut self, blend: wgpu::BlendState) -> Self {
        self.blend = Some(blend);
        self
    }

    pub fn constants(mut self, constants: &'a [(&'a str, f64)]) -> Self {
        self.constants = constants;
        self
    }
}

/// Builds the render pipeline described by `pass`.
pub fn fullscreen_pipeline(device: &wgpu::Device, pass: FullscreenPipeline<'_>) -> wgpu::RenderPipeline {
    let pipeline_cache = super::cache::borrow_pipeline_cache(device);
    let targets = [Some(wgpu::ColorTargetState {
        format: pass.format,
        blend: pass.blend,
        write_mask: wgpu::ColorWrites::ALL,
    })];
    let pipeline = match pass.shaders {
        FullscreenShaders::Raw { vertex, fragment } => {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(pass.label),
                layout: Some(pass.layout),
                vertex: wgpu::VertexState {
                    module: vertex,
                    entry_point: Some(pass.vertex_entry),
                    compilation_options: Default::default(),
                    buffers: pass.vertex_buffers,
                },
                primitive: pass.primitive,
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: fragment,
                    entry_point: Some(pass.fragment_entry),
                    compilation_options: wgpu::PipelineCompilationOptions {
                        constants: pass.constants,
                        ..Default::default()
                    },
                    targets: &targets,
                }),
                multiview_mask: None,
                cache: pipeline_cache.as_deref(),
            })
        }
        FullscreenShaders::Tracked { vertex, fragment } => crate::dxbc::create_render_pipeline_pair(
            device,
            vertex,
            fragment,
            &crate::dxbc::RenderPipelineSpec {
                label: Some(pass.label),
                layout: Some(pass.layout),
                vertex_entry: Some(pass.vertex_entry),
                vertex_buffers: pass.vertex_buffers,
                primitive: pass.primitive,
                fragment_entry: Some(pass.fragment_entry),
                fragment_constants: pass.constants,
                targets: &targets,
                cache: pipeline_cache.as_deref(),
            },
        ),
    };
    super::cache::note_pipeline_compiled(device);
    pipeline
}
