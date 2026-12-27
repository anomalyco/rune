//! Cross-platform shader-module and render-pipeline helpers shared by `dxbc` on Windows and
//! mounted directly as `crate::dxbc` on non-Windows targets.
//!
//! Keeps `Shaders`, `RenderPipelineSpec`, the WGSL shader-module and render-pipeline helpers,
//! and (on Windows or non-`wasm32` unit tests) `pinned_spec_index` in one place so non-Windows
//! builds skip parsing `dxbc.rs`, `dxbc/passes.rs`, and `dxbc/fx_passes.rs` and never reference
//! `rune_gpu::builtin_dxbc`.

#![forbid(unsafe_code)]

/// Render pipeline descriptor helper for [`Shaders::create_render_pipeline`] and
/// [`create_render_pipeline_pair`].
#[doc(hidden)]
pub struct RenderPipelineSpec<'a> {
    pub label: Option<&'a str>,
    pub layout: Option<&'a rune_gpu::PipelineLayout>,
    pub vertex_entry: Option<&'a str>,
    pub vertex_buffers: &'a [Option<rune_gpu::VertexBufferLayout<'a>>],
    pub primitive: rune_gpu::PrimitiveState,
    pub fragment_entry: Option<&'a str>,
    pub fragment_constants: &'a [(&'a str, f64)],
    pub targets: &'a [Option<rune_gpu::ColorTargetState>],
    pub cache: Option<&'a rune_gpu::PipelineCache>,
}

/// Builds a render pipeline from a vertex/fragment shader pair.
#[doc(hidden)]
pub fn create_render_pipeline_pair(
    device: &rune_gpu::Device,
    vertex: &rune_gpu::ShaderModule,
    fragment: &rune_gpu::ShaderModule,
    precompiled: bool,
    spec: &RenderPipelineSpec<'_>,
) -> rune_gpu::RenderPipeline {
    crate::pipelines::cache::create_render_pipeline_with_meta(
        device,
        &rune_gpu::RenderPipelineDescriptor {
            label: spec.label,
            layout: spec.layout,
            vertex: rune_gpu::VertexState {
                module: vertex,
                entry_point: spec.vertex_entry,
                compilation_options: Default::default(),
                buffers: spec.vertex_buffers,
            },
            primitive: spec.primitive,
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(rune_gpu::FragmentState {
                module: fragment,
                entry_point: spec.fragment_entry,
                compilation_options: rune_gpu::PipelineCompilationOptions {
                    constants: spec.fragment_constants,
                    ..Default::default()
                },
                targets: spec.targets,
            }),
            multiview_mask: None,
            cache: spec.cache,
        },
        precompiled,
    )
}

/// Builds a render pipeline using `shader` for both vertex and fragment stages.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)]
pub fn create_render_pipeline_with_shader(
    device: &rune_gpu::Device,
    shader: &rune_gpu::ShaderModule,
    precompiled: bool,
    spec: &RenderPipelineSpec<'_>,
) -> rune_gpu::RenderPipeline {
    create_render_pipeline_pair(device, shader, shader, precompiled, spec)
}

/// Creates a flat-core WGSL shader module on `device` without registering `uber_*` archives,
/// letting ThinLTO/FatLTO dead-strip the full uber archive in flat-only binaries.
fn shader_from_flat_wgsl(
    device: &rune_gpu::Device,
    label: Option<&str>,
    wgsl: &str,
) -> rune_gpu::ShaderModule {
    device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
        label,
        source: rune_gpu::ShaderSource::Wgsl(wgsl.into()),
    })
}

/// Creates a WGSL shader module on `device`, ensuring `rune-gpu`'s lazy uber archive is
/// registered first so all built-in shaders resolve from precompiled bytecode.
#[doc(hidden)]
pub fn shader_from_wgsl(
    device: &rune_gpu::Device,
    label: Option<&str>,
    wgsl: &str,
) -> rune_gpu::ShaderModule {
    #[cfg(any(feature = "uber-shaders", test))]
    rune_gpu::register_uber_shader_library();
    shader_from_flat_wgsl(device, label, wgsl)
}

/// The uber shader's modules: one WGSL (or metallib) module for both stages, or one
/// precompiled module per stage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shaders {
    pub vertex: rune_gpu::ShaderModule,
    pub fragment: rune_gpu::ShaderModule,
    #[doc(hidden)] pub precompiled: bool,
    /// Bypasses `rune_gpu::builtin_dxbc` archive lookups when creating pipelines from this WGSL
    /// module so Windows DX12 WARP compiles Windfoil `uber` at runtime on every format/blend build.
    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    pub bypass_dxbc_archive: bool,
}

impl Shaders {
    pub fn one(module: rune_gpu::ShaderModule) -> Self {
        Self {
            vertex: module.clone(),
            fragment: module,
            precompiled: true,
            #[cfg(target_os = "windows")]
            bypass_dxbc_archive: false,
        }
    }

    /// Creates a single WGSL `ShaderModule` for both stages, registering `uber_*` archives.
    pub fn from_wgsl(device: &rune_gpu::Device, label: Option<&str>, wgsl: &str) -> Self {
        let module = shader_from_wgsl(device, label, wgsl);
        Self {
            vertex: module.clone(),
            fragment: module,
            precompiled: false,
            #[cfg(target_os = "windows")]
            bypass_dxbc_archive: false,
        }
    }

    /// Creates a Windfoil uber WGSL `ShaderModule` pair, bypassing the precompiled DXBC archive
    /// on Windows DX12 WARP when runtime WGSL compilation is available.
    #[cfg_attr(not(any(feature = "uber-shaders", test)), allow(dead_code))]
    pub(crate) fn from_windfoil_wgsl(device: &rune_gpu::Device, wgsl: &str) -> Self {
        #[cfg(target_os = "windows")]
        if super::skips_precompiled_uber(device) {
            return super::windfoil_wgsl_for_warp(device, wgsl);
        }
        Self::from_wgsl(device, Some("uber"), wgsl)
    }

    /// Creates a single flat-core WGSL `ShaderModule` for both stages without registering
    /// `uber_*` archives, so flat-only callers let ThinLTO/FatLTO dead-strip `UBER_ARCHIVE`.
    pub fn from_flat_wgsl(device: &rune_gpu::Device, label: Option<&str>, wgsl: &str) -> Self {
        let module = shader_from_flat_wgsl(device, label, wgsl);
        Self {
            vertex: module.clone(),
            fragment: module,
            precompiled: false,
            #[cfg(target_os = "windows")]
            bypass_dxbc_archive: false,
        }
    }

    /// Creates a single WGSL `ShaderModule` for both stages of a built-in `effects_*` shader,
    /// registering the lazy effects archive without pulling `uber_*` archives into callers.
    #[inline]
    #[doc(hidden)]
    pub fn from_effect_wgsl(
        device: &rune_gpu::Device,
        label: Option<&str>,
        wgsl: &str,
    ) -> Self {
        rune_gpu::register_effects_metallib();
        Self::from_flat_wgsl(device, label, wgsl)
    }

    /// Builds a render pipeline using `self.vertex` and `self.fragment`.
    #[doc(hidden)]
    pub fn create_render_pipeline(
        &self,
        device: &rune_gpu::Device,
        spec: &RenderPipelineSpec<'_>,
    ) -> rune_gpu::RenderPipeline {
        #[cfg(target_os = "windows")]
        if self.bypass_dxbc_archive {
            return rune_gpu::builtin_dxbc::with_enabled(false, || {
                create_render_pipeline_pair(device, &self.vertex, &self.fragment, self.precompiled, spec)
            });
        }
        create_render_pipeline_pair(device, &self.vertex, &self.fragment, self.precompiled, spec)
    }
}

/// Compiles Windfoil's WGSL module and pipeline inside a synchronous GPU error scope, bypassing
/// `rune_gpu::builtin_dxbc` on Windows DX12 WARP when runtime WGSL compilation is available.
#[cfg_attr(not(any(feature = "uber-shaders", test)), allow(dead_code))]
pub(crate) fn compile_windfoil(
    device: &rune_gpu::Device,
    wgsl: &str,
    make_pipeline: impl FnOnce(&Shaders) -> rune_gpu::RenderPipeline,
) -> Result<(Shaders, rune_gpu::RenderPipeline), String> {
    crate::shader_check::checked_sync(device, || {
        let shader = Shaders::from_windfoil_wgsl(device, wgsl);
        let pipeline = make_pipeline(&shader);
        (shader, pipeline)
    })
    .map_err(Into::into)
}

/// Maps a runtime pinned pipeline slot (`variant::PINNED_SLOT_*`) to its index in `DXBC_PINNED`,
/// returning `None` for non-DX12 slots (and keeping slot 6 `Layer` distinct from `Kind::Triangle` 6).
#[cfg(any(target_os = "windows", all(test, not(target_arch = "wasm32"))))]
pub fn pinned_spec_index(slot: usize) -> Option<usize> {
    crate::variant::DXBC_PINNED
        .iter()
        .position(|spec| spec.slot == slot)
}
