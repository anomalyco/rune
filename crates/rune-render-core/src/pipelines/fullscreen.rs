//! The render-pipeline descriptor every fullscreen pass shares: one vertex/fragment shader pair,
//! a fullscreen triangle with no vertex input by default, and one colour target with no blending.
//! Partial-damage blits and clears, the straight-alpha pass, layer and backdrop blurs, and the
//! atlas fill differ only in the pieces [`FullscreenPipeline`] exposes.

enum FullscreenShaders<'a> {
    Raw { vertex: &'a rune_gpu::ShaderModule, fragment: &'a rune_gpu::ShaderModule },
    Tracked {
        vertex: &'a rune_gpu::ShaderModule,
        fragment: &'a rune_gpu::ShaderModule,
        #[cfg(target_os = "windows")]
        bypass_dxbc_archive: bool,
    },
}

/// One fullscreen pass's inputs. [`FullscreenPipeline::new`] takes the common shape
/// (`vs`/`fs`, no vertex input, no blend, no shader constants); the setters override the few
/// passes that draw the uber shader's vertices or add a blend.
pub struct FullscreenPipeline<'a> {
    label: &'a str,
    layout: &'a rune_gpu::PipelineLayout,
    shaders: FullscreenShaders<'a>,
    vertex_entry: &'a str,
    fragment_entry: &'a str,
    format: rune_gpu::TextureFormat,
    primitive: rune_gpu::PrimitiveState,
    vertex_buffers: &'a [Option<rune_gpu::VertexBufferLayout<'a>>],
    blend: Option<rune_gpu::BlendState>,
    constants: &'a [(&'a str, f64)],
    use_uber_cache: bool,
}

impl<'a> FullscreenPipeline<'a> {
    pub fn new(
        label: &'a str,
        layout: &'a rune_gpu::PipelineLayout,
        vertex: &'a rune_gpu::ShaderModule,
        fragment: &'a rune_gpu::ShaderModule,
        format: rune_gpu::TextureFormat,
    ) -> Self {
        Self::with_shaders(label, layout, FullscreenShaders::Raw { vertex, fragment }, format)
    }

    pub(crate) fn tracked(
        label: &'a str,
        layout: &'a rune_gpu::PipelineLayout,
        shader: &'a rune_gpu::ShaderModule,
        format: rune_gpu::TextureFormat,
    ) -> Self {
        Self::with_shaders(
            label,
            layout,
            FullscreenShaders::Tracked {
                vertex: shader,
                fragment: shader,
                #[cfg(target_os = "windows")]
                bypass_dxbc_archive: false,
            },
            format,
        )
    }

    #[doc(hidden)]
    pub fn shaders(
        label: &'a str,
        layout: &'a rune_gpu::PipelineLayout,
        shaders: &'a crate::dxbc::Shaders,
        format: rune_gpu::TextureFormat,
    ) -> Self {
        Self::with_shaders(
            label,
            layout,
            FullscreenShaders::Tracked {
                vertex: &shaders.vertex,
                fragment: &shaders.fragment,
                #[cfg(target_os = "windows")]
                bypass_dxbc_archive: shaders.bypass_dxbc_archive,
            },
            format,
        )
    }

    fn with_shaders(
        label: &'a str,
        layout: &'a rune_gpu::PipelineLayout,
        shaders: FullscreenShaders<'a>,
        format: rune_gpu::TextureFormat,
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
            use_uber_cache: false,
        }
    }

    pub fn fragment_entry(mut self, entry: &'a str) -> Self {
        self.fragment_entry = entry;
        self
    }

    /// Draw the uber shader's instanced vertices instead of a clip-space triangle.
    pub fn uber(
        mut self,
        buffers: &'a [Option<rune_gpu::VertexBufferLayout<'a>>],
        primitive: rune_gpu::PrimitiveState,
    ) -> Self {
        self.vertex_buffers = buffers;
        self.primitive = primitive;
        self
    }

    pub fn blend(mut self, blend: rune_gpu::BlendState) -> Self {
        self.blend = Some(blend);
        self
    }

    pub fn constants(mut self, constants: &'a [(&'a str, f64)]) -> Self {
        self.constants = constants;
        self
    }

    /// Routes Vulkan pipeline caching to the startup-critical uber tier (`vku-*.bin`).
    pub(crate) fn uber_cache(mut self) -> Self {
        self.use_uber_cache = true;
        self
    }
}

/// Builds the render pipeline described by `pass`.
pub fn fullscreen_pipeline(device: &rune_gpu::Device, pass: FullscreenPipeline<'_>) -> rune_gpu::RenderPipeline {
    let pipeline_cache = if pass.use_uber_cache {
        super::cache::borrow_uber_pipeline_cache(device)
    } else {
        super::cache::borrow_pipeline_cache(device)
    };
    let targets =
        [Some(rune_gpu::ColorTargetState { format: pass.format, blend: pass.blend, write_mask: rune_gpu::ColorWrites::ALL })];
    let pipeline = match pass.shaders {
        FullscreenShaders::Raw { vertex, fragment } => crate::pipelines::cache::create_render_pipeline(
            device,
            &rune_gpu::RenderPipelineDescriptor {
                label: Some(pass.label),
                layout: Some(pass.layout),
                vertex: rune_gpu::VertexState {
                    module: vertex,
                    entry_point: Some(pass.vertex_entry),
                    compilation_options: Default::default(),
                    buffers: pass.vertex_buffers,
                },
                primitive: pass.primitive,
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(rune_gpu::FragmentState {
                    module: fragment,
                    entry_point: Some(pass.fragment_entry),
                    compilation_options: rune_gpu::PipelineCompilationOptions {
                        constants: pass.constants,
                        ..Default::default()
                    },
                    targets: &targets,
                }),
                multiview_mask: None,
                cache: pipeline_cache.as_deref(),
            },
        ),
        FullscreenShaders::Tracked {
            vertex,
            fragment,
            #[cfg(target_os = "windows")]
            bypass_dxbc_archive,
        } => {
            let spec = crate::dxbc::RenderPipelineSpec {
                label: Some(pass.label),
                layout: Some(pass.layout),
                vertex_entry: Some(pass.vertex_entry),
                vertex_buffers: pass.vertex_buffers,
                primitive: pass.primitive,
                fragment_entry: Some(pass.fragment_entry),
                fragment_constants: pass.constants,
                targets: &targets,
                cache: pipeline_cache.as_deref(),
            };
            #[cfg(target_os = "windows")]
            if bypass_dxbc_archive {
                rune_gpu::builtin_dxbc::with_enabled(false, || {
                    crate::dxbc::create_render_pipeline_pair(device, vertex, fragment, false, &spec)
                })
            } else {
                crate::dxbc::create_render_pipeline_pair(device, vertex, fragment, false, &spec)
            }
            #[cfg(not(target_os = "windows"))]
            crate::dxbc::create_render_pipeline_pair(device, vertex, fragment, false, &spec)
        }
    };
    if pipeline_cache.is_some() {
        if pass.use_uber_cache {
            super::cache::note_uber_pipeline_compiled(device);
        } else {
            super::cache::note_pipeline_compiled(device);
        }
    }
    pipeline
}
