//! Graphics and compute PSO creation with process-wide `DX12_PSO_LOCK` serialization
//! (preventing `dxilconv.dll+0xB28E5` concurrent LLVM `DenseMap` crash), dual-source blending,
//! `LOC` vertex semantics, and immediate shader-IR drop.

#![allow(unsafe_code)]

use std::ptr;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::win_com::d3d12::*;
use crate::win_com::{D3D_PRIMITIVE_TOPOLOGY, DXGI_FORMAT, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};

use super::cache::{Dx12PipelineCache, format_pso_name, hash_compute_pso, hash_graphics_pso};
use super::Dx12PipelineLayout;
use crate::dx12::command::pass_state::MAX_VERTEX_BUFFERS;
use crate::dx12::shader::{Dx12ShaderModule, Dx12ShaderRef, ShaderStageKind, is_dxil_container};
use crate::dx12::{
    Dx12Error, borrow_interface_temporarily, map_blend_factor, map_blend_op, map_compare_function,
    map_stencil_op, map_texture_format, map_topology, map_vertex_format, set_debug_name,
};
use crate::types;

const MAX_COLOR_TARGETS: usize = 8;

#[cfg(feature = "wgsl-compiler")]
fn validate_stage_layout(
    label: &str,
    source: &str,
    stage: crate::wgsl_hooks::HookShaderStage,
    entry_point: &str,
    layout: &Dx12PipelineLayout,
) -> Result<(), Dx12Error> {
    crate::wgsl_hooks::validate_source_stage_bindings(source, stage, Some(entry_point), |group| {
        layout.group_layouts.get(group as usize).and_then(|opt| opt.as_deref())
    })
    .map_err(|msg| Dx12Error::InvalidArgument(format!("{label}: {msg}")))
}

/// Process-wide serialization lock around raw `ID3D12Device::CreateGraphicsPipelineState` and
/// `CreateComputePipelineState` FFI calls that may enter `dxilconv.dll` or run on legacy/software
/// drivers.
///
/// Prevents the `dxilconv.dll+0xB28E5` LLVM `ManagedStatic<PassRegistry>` `DenseMap` concurrent
/// initialization crash when multiple threads compile DXBC pipelines simultaneously. Verified
/// DXIL-only pipelines on supported hardware adapters bypass `dxilconv.dll` and skip this lock.
pub static DX12_PSO_LOCK: Mutex<()> = Mutex::new(());

/// Returns `true` when creating a PSO from `stage_bytecodes` must hold [`DX12_PSO_LOCK`].
///
/// Verified DXIL-only pipelines on adapters with `allow_parallel_dxil_pso` bypass `dxilconv.dll`
/// and may call `Create*PipelineState` concurrently across threads. DXBC, mixed, empty, or
/// malformed containers, as well as software adapters and pre-31 Intel drivers, stay serialized.
#[inline]
#[must_use]
pub(crate) fn should_lock_pso_creation(
    allow_parallel_dxil_pso: bool,
    stage_bytecodes: &[&[u8]],
) -> bool {
    !allow_parallel_dxil_pso
        || stage_bytecodes.is_empty()
        || !stage_bytecodes.iter().all(|bytes| is_dxil_container(bytes))
}

/// Acquires [`DX12_PSO_LOCK`] when [`should_lock_pso_creation`] requires serialization.
#[inline]
fn lock_pso_creation_if_needed(
    allow_parallel_dxil_pso: bool,
    stage_bytecodes: &[&[u8]],
) -> Option<MutexGuard<'static, ()>> {
    should_lock_pso_creation(allow_parallel_dxil_pso, stage_bytecodes)
        .then(|| DX12_PSO_LOCK.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Vertex stage descriptor for [`Dx12RenderPipelineDescriptor`].
pub struct Dx12VertexState<'a> {
    pub module: &'a Dx12ShaderModule,
    pub entry_point: &'a str,
    pub buffers: &'a [Option<types::VertexBufferLayout<'a>>],
    pub constants: &'a [(&'a str, f64)],
}

/// Fragment stage descriptor for [`Dx12RenderPipelineDescriptor`].
pub struct Dx12FragmentState<'a> {
    pub module: &'a Dx12ShaderModule,
    pub entry_point: &'a str,
    pub targets: &'a [Option<types::ColorTargetState>],
    pub constants: &'a [(&'a str, f64)],
}

/// Descriptor for creating a [`Dx12RenderPipeline`].
pub struct Dx12RenderPipelineDescriptor<'a> {
    pub label: types::Label<'a>,
    pub layout: &'a Dx12PipelineLayout,
    pub vertex: Dx12VertexState<'a>,
    pub primitive: types::PrimitiveState,
    pub depth_stencil: Option<types::DepthStencilState>,
    pub multisample: types::MultisampleState,
    pub fragment: Option<Dx12FragmentState<'a>>,
}

pub(crate) struct Dx12VertexStageRef<'a> {
    pub(crate) module: Dx12ShaderRef<'a>,
    pub(crate) entry_point: &'a str,
    pub(crate) buffers: &'a [Option<types::VertexBufferLayout<'a>>],
    pub(crate) constants: &'a [(&'a str, f64)],
}

pub(crate) struct Dx12FragmentStageRef<'a> {
    pub(crate) module: Dx12ShaderRef<'a>,
    pub(crate) entry_point: &'a str,
    pub(crate) targets: &'a [Option<types::ColorTargetState>],
    pub(crate) constants: &'a [(&'a str, f64)],
}

pub(crate) struct Dx12RenderPipelineRef<'a> {
    pub(crate) label: types::Label<'a>,
    pub(crate) layout: &'a Dx12PipelineLayout,
    pub(crate) vertex: Dx12VertexStageRef<'a>,
    pub(crate) primitive: types::PrimitiveState,
    pub(crate) depth_stencil: Option<types::DepthStencilState>,
    pub(crate) multisample: types::MultisampleState,
    pub(crate) fragment: Option<Dx12FragmentStageRef<'a>>,
}

/// Concrete zero-vtable DX12 graphics pipeline state.
///
/// Drops all shader bytecode/IR immediately after `CreateGraphicsPipelineState` returns.
#[derive(Clone)]
pub struct Dx12RenderPipeline {
    pub raw: ID3D12PipelineState,
    pub layout: Arc<Dx12PipelineLayout>,
    pub topology: D3D_PRIMITIVE_TOPOLOGY,
    pub vertex_strides: Arc<[u32]>,
    pub(crate) required_vertex_slots: u32,
}

impl Dx12RenderPipeline {
    #[allow(dead_code)]
    pub(crate) fn new(
        device: &ID3D12Device,
        desc: &Dx12RenderPipelineDescriptor<'_>,
    ) -> Result<Self, Dx12Error> {
        Self::new_with_cache(device, desc, None, &crate::Dx12Compiler::Auto, false, false)
    }

    pub(crate) fn new_with_cache(
        device: &ID3D12Device,
        desc: &Dx12RenderPipelineDescriptor<'_>,
        cache: Option<&Dx12PipelineCache>,
        shader_compiler: &crate::Dx12Compiler,
        is_software: bool,
        allow_parallel_dxil_pso: bool,
    ) -> Result<Self, Dx12Error> {
        let ref_desc = Dx12RenderPipelineRef {
            label: desc.label,
            layout: desc.layout,
            vertex: Dx12VertexStageRef {
                module: Dx12ShaderRef::Module(desc.vertex.module),
                entry_point: desc.vertex.entry_point,
                buffers: desc.vertex.buffers,
                constants: desc.vertex.constants,
            },
            primitive: desc.primitive,
            depth_stencil: desc.depth_stencil.clone(),
            multisample: desc.multisample,
            fragment: desc.fragment.as_ref().map(|f| Dx12FragmentStageRef {
                module: Dx12ShaderRef::Module(f.module),
                entry_point: f.entry_point,
                targets: f.targets,
                constants: f.constants,
            }),
        };
        Self::new_with_cache_ref(
            device,
            &ref_desc,
            cache,
            shader_compiler,
            is_software,
            allow_parallel_dxil_pso,
        )
    }

    pub(crate) fn new_with_cache_ref(
        device: &ID3D12Device,
        desc: &Dx12RenderPipelineRef<'_>,
        cache: Option<&Dx12PipelineCache>,
        shader_compiler: &crate::Dx12Compiler,
        is_software: bool,
        allow_parallel_dxil_pso: bool,
    ) -> Result<Self, Dx12Error> {
        let vs_pre = desc.vertex.module.try_resolve_precompiled(
            desc.vertex.entry_point,
            &desc.layout.bindings,
            desc.vertex.constants,
        );
        let fs_pre = desc.fragment.as_ref().and_then(|frag| {
            frag.module.try_resolve_precompiled(
                frag.entry_point,
                &desc.layout.bindings,
                frag.constants,
            )
        });
        // Reuse precompiled WGSL bytecode only when both selected stages match; otherwise compile
        // every WGSL stage together so runtime `TEXCOORD{N}` varyings never pair with precompiled
        // Naga `LOC{N}` varyings (and specialized fragment overrides stay aligned).
        let both_precompiled = vs_pre.is_some() && (desc.fragment.is_none() || fs_pre.is_some());
        #[cfg(feature = "wgsl-compiler")]
        if !both_precompiled {
            let label = desc.label.unwrap_or("RenderPipeline");
            if let Some(src) = desc.vertex.module.wgsl_source() {
                validate_stage_layout(
                    label,
                    src,
                    crate::wgsl_hooks::HookShaderStage::Vertex,
                    desc.vertex.entry_point,
                    desc.layout,
                )?;
            }
            if let Some(frag) = &desc.fragment
                && let Some(src) = frag.module.wgsl_source()
            {
                validate_stage_layout(
                    label,
                    src,
                    crate::wgsl_hooks::HookShaderStage::Fragment,
                    frag.entry_point,
                    desc.layout,
                )?;
            }
        }
        let vs_bytes = desc
            .vertex
            .module
            .resolve_bytecode_with_precompiled(
                desc.vertex.entry_point,
                ShaderStageKind::Vertex,
                &desc.layout.bindings,
                desc.vertex.constants,
                vs_pre.filter(|_| both_precompiled),
                None,
                shader_compiler,
                is_software,
            )
            .map_err(|e| Dx12Error::InvalidArgument(e.to_string()))?;
        let paired_vertex =
            desc.vertex.module.wgsl_source().map(|src| (src, desc.vertex.entry_point));
        let fs_bytes = match &desc.fragment {
            Some(frag) => Some(
                frag.module
                    .resolve_bytecode_with_precompiled(
                        frag.entry_point,
                        ShaderStageKind::Fragment,
                        &desc.layout.bindings,
                        frag.constants,
                        fs_pre.filter(|_| both_precompiled),
                        paired_vertex,
                        shader_compiler,
                        is_software,
                    )
                    .map_err(|e| Dx12Error::InvalidArgument(e.to_string()))?,
            ),
            None => None,
        };

        if desc.vertex.buffers.len() > MAX_VERTEX_BUFFERS {
            return Err(Dx12Error::InvalidArgument(format!(
                "render pipeline has {} vertex buffers (maximum {MAX_VERTEX_BUFFERS})",
                desc.vertex.buffers.len()
            )));
        }
        let mut input_elements = Vec::new();
        let mut vertex_strides = Vec::with_capacity(desc.vertex.buffers.len());
        let mut required_vertex_slots = 0u32;
        for (slot, opt_buf) in desc.vertex.buffers.iter().enumerate() {
            let Some(vbuf) = opt_buf else {
                vertex_strides.push(0);
                continue;
            };
            required_vertex_slots |= 1u32 << slot;
            let stride = u32::try_from(vbuf.array_stride).map_err(|_| {
                Dx12Error::InvalidArgument(format!(
                    "vertex buffer slot {slot} array_stride {} exceeds u32::MAX",
                    vbuf.array_stride
                ))
            })?;
            vertex_strides.push(stride);
            let (slot_class, step_rate) = match vbuf.step_mode {
                types::VertexStepMode::Vertex => {
                    (D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA, 0)
                }
                types::VertexStepMode::Instance => {
                    (D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA, 1)
                }
            };
            for attr in vbuf.attributes {
                let offset = u32::try_from(attr.offset).map_err(|_| {
                    Dx12Error::InvalidArgument(format!(
                        "vertex attribute at slot {slot} location {} offset {} exceeds u32::MAX",
                        attr.shader_location, attr.offset
                    ))
                })?;
                let format = map_vertex_format(attr.format);
                if format == DXGI_FORMAT_UNKNOWN {
                    return Err(Dx12Error::InvalidArgument(format!(
                        "unsupported vertex attribute format {:?} at slot {slot} location {}",
                        attr.format, attr.shader_location
                    )));
                }
                input_elements.push(D3D12_INPUT_ELEMENT_DESC {
                    SemanticName: c"LOC".as_ptr().cast(),
                    SemanticIndex: attr.shader_location,
                    Format: format,
                    InputSlot: slot as u32,
                    AlignedByteOffset: offset,
                    InputSlotClass: slot_class,
                    InstanceDataStepRate: step_rate,
                });
            }
        }

        let mut rtv_formats = [DXGI_FORMAT_UNKNOWN; MAX_COLOR_TARGETS];
        let mut rt_blends = [D3D12_RENDER_TARGET_BLEND_DESC::default(); MAX_COLOR_TARGETS];
        let num_rtvs = if let Some(ref frag) = desc.fragment {
            if frag.targets.len() > MAX_COLOR_TARGETS {
                return Err(Dx12Error::InvalidArgument(format!(
                    "render pipeline has {} color targets (maximum {MAX_COLOR_TARGETS})",
                    frag.targets.len()
                )));
            }
            for (i, opt_ct) in frag.targets.iter().enumerate() {
                let Some(ct) = opt_ct else { continue };
                let format = map_texture_format(ct.format);
                if format == DXGI_FORMAT_UNKNOWN {
                    return Err(Dx12Error::InvalidArgument(format!(
                        "unsupported color target format {:?} at slot {i}",
                        ct.format
                    )));
                }
                rtv_formats[i] = format;
                let mut bd = D3D12_RENDER_TARGET_BLEND_DESC {
                    RenderTargetWriteMask: ct.write_mask.bits() as u8,
                    ..Default::default()
                };
                if let Some(blend) = ct.blend {
                    bd.BlendEnable = true.into();
                    bd.SrcBlend = map_blend_factor(blend.color.src_factor, false);
                    bd.DestBlend = map_blend_factor(blend.color.dst_factor, false);
                    bd.BlendOp = map_blend_op(blend.color.operation);
                    bd.SrcBlendAlpha = map_blend_factor(blend.alpha.src_factor, true);
                    bd.DestBlendAlpha = map_blend_factor(blend.alpha.dst_factor, true);
                    bd.BlendOpAlpha = map_blend_op(blend.alpha.operation);
                }
                rt_blends[i] = bd;
            }
            frag.targets.len() as u32
        } else {
            0
        };

        let (topology_type, topology) = map_topology(desc.primitive.topology);
        let bias = desc.depth_stencil.as_ref().map(|d| d.bias).unwrap_or_default();
        let rasterizer = D3D12_RASTERIZER_DESC {
            FillMode: match desc.primitive.polygon_mode {
                types::PolygonMode::Fill => D3D12_FILL_MODE_SOLID,
                types::PolygonMode::Line | types::PolygonMode::Point => D3D12_FILL_MODE_WIREFRAME,
            },
            CullMode: match desc.primitive.cull_mode {
                None => D3D12_CULL_MODE_NONE,
                Some(types::Face::Front) => D3D12_CULL_MODE_FRONT,
                Some(types::Face::Back) => D3D12_CULL_MODE_BACK,
            },
            FrontCounterClockwise: (desc.primitive.front_face == types::FrontFace::Ccw).into(),
            DepthBias: bias.constant,
            DepthBiasClamp: bias.clamp,
            SlopeScaledDepthBias: bias.slope_scale,
            DepthClipEnable: (!desc.primitive.unclipped_depth).into(),
            MultisampleEnable: (desc.multisample.count > 1).into(),
            ForcedSampleCount: 0,
            AntialiasedLineEnable: false.into(),
            ConservativeRaster: if desc.primitive.conservative {
                D3D12_CONSERVATIVE_RASTERIZATION_MODE_ON
            } else {
                D3D12_CONSERVATIVE_RASTERIZATION_MODE_OFF
            },
        };

        let (ds_state, dsv_format): (D3D12_DEPTH_STENCIL_DESC, DXGI_FORMAT) =
            if let Some(ref ds) = desc.depth_stencil {
                let dsv_format = map_texture_format(ds.format);
                if dsv_format == DXGI_FORMAT_UNKNOWN {
                    return Err(Dx12Error::InvalidArgument(format!(
                        "unsupported depth-stencil format {:?}",
                        ds.format
                    )));
                }
                let map_face = |f: types::StencilFaceState| D3D12_DEPTH_STENCILOP_DESC {
                    StencilFailOp: map_stencil_op(f.fail_op),
                    StencilDepthFailOp: map_stencil_op(f.depth_fail_op),
                    StencilPassOp: map_stencil_op(f.pass_op),
                    StencilFunc: map_compare_function(f.compare),
                };
                (
                    D3D12_DEPTH_STENCIL_DESC {
                        DepthEnable: ds.is_depth_enabled().into(),
                        DepthWriteMask: if ds.depth_write_enabled.unwrap_or(false) {
                            D3D12_DEPTH_WRITE_MASK_ALL
                        } else {
                            D3D12_DEPTH_WRITE_MASK_ZERO
                        },
                        DepthFunc: ds
                            .depth_compare
                            .map_or(D3D12_COMPARISON_FUNC_ALWAYS, map_compare_function),
                        StencilEnable: ds.stencil.is_enabled().into(),
                        StencilReadMask: ds.stencil.read_mask as u8,
                        StencilWriteMask: ds.stencil.write_mask as u8,
                        FrontFace: map_face(ds.stencil.front),
                        BackFace: map_face(ds.stencil.back),
                    },
                    dsv_format,
                )
            } else {
                (D3D12_DEPTH_STENCIL_DESC::default(), DXGI_FORMAT_UNKNOWN)
            };

        let pso_desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            // SAFETY: `desc.layout.raw` outlives `CreateGraphicsPipelineState`.
            pRootSignature: unsafe { borrow_interface_temporarily(&desc.layout.raw) },
            VS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: vs_bytes.as_ptr().cast(),
                BytecodeLength: vs_bytes.len(),
            },
            PS: fs_bytes.as_ref().map_or_else(D3D12_SHADER_BYTECODE::default, |b| {
                D3D12_SHADER_BYTECODE {
                    pShaderBytecode: b.as_ptr().cast(),
                    BytecodeLength: b.len(),
                }
            }),
            BlendState: D3D12_BLEND_DESC {
                AlphaToCoverageEnable: desc.multisample.alpha_to_coverage_enabled.into(),
                IndependentBlendEnable: true.into(),
                RenderTarget: rt_blends,
            },
            SampleMask: desc.multisample.mask as u32,
            RasterizerState: rasterizer,
            DepthStencilState: ds_state,
            InputLayout: D3D12_INPUT_LAYOUT_DESC {
                pInputElementDescs: if input_elements.is_empty() {
                    ptr::null()
                } else {
                    input_elements.as_ptr()
                },
                NumElements: input_elements.len() as u32,
            },
            IBStripCutValue: match desc.primitive.strip_index_format {
                Some(types::IndexFormat::Uint16) => D3D12_INDEX_BUFFER_STRIP_CUT_VALUE_0xFFFF,
                Some(types::IndexFormat::Uint32) => D3D12_INDEX_BUFFER_STRIP_CUT_VALUE_0xFFFFFFFF,
                None => D3D12_INDEX_BUFFER_STRIP_CUT_VALUE_DISABLED,
            },
            PrimitiveTopologyType: topology_type,
            NumRenderTargets: num_rtvs,
            RTVFormats: rtv_formats,
            DSVFormat: dsv_format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: desc.multisample.count.max(1),
                Quality: 0,
            },
            NodeMask: 0,
            ..Default::default()
        };

        let cache_name = cache.filter(|c| c.is_valid()).map(|_| {
            // SAFETY: every `SemanticName` in `input_elements` is static NUL-terminated `c"LOC"`.
            let digest = unsafe {
                hash_graphics_pso(
                    &desc.layout.root_signature_hash,
                    &vs_bytes,
                    fs_bytes.as_deref(),
                    &pso_desc,
                    &input_elements,
                )
            };
            format_pso_name(&digest)
        });

        // Serialize non-DXIL (and software / pre-31 Intel) PSO creation process-wide to prevent
        // the `dxilconv.dll+0xB28E5` crash. Verified DXIL-only pipelines run in parallel;
        // `Dx12PipelineCache` serializes its own `ID3D12PipelineLibrary` load/store calls.
        let raw: ID3D12PipelineState = {
            let _pso_guard = match fs_bytes.as_deref() {
                Some(fs) => {
                    lock_pso_creation_if_needed(allow_parallel_dxil_pso, &[&*vs_bytes, fs])
                }
                None => lock_pso_creation_if_needed(allow_parallel_dxil_pso, &[&*vs_bytes]),
            };
            let cached = match (cache, cache_name.as_ref()) {
                (Some(c), Some(name)) => {
                    // SAFETY: `name` is NUL-terminated and all pointers inside `pso_desc` remain
                    // valid through the synchronous `LoadGraphicsPipeline` call.
                    unsafe { c.load_graphics(name, &pso_desc) }
                }
                _ => None,
            };
            if let Some(hit) = cached {
                Ok(hit)
            } else {
                // SAFETY: all pointers inside `pso_desc` remain valid through the synchronous FFI call.
                let created = unsafe { device.CreateGraphicsPipelineState(&pso_desc) };
                if let (Ok(pso), Some(c), Some(name)) = (&created, cache, cache_name.as_ref()) {
                    c.store(name, pso);
                }
                created
            }
        }
        .map_err(|e| Dx12Error::from_win("CreateGraphicsPipelineState", &e))?;
        set_debug_name(&raw, desc.label);

        // `vs_bytes` and `fs_bytes` drop immediately here — zero retained shader IR!
        Ok(Self {
            raw,
            layout: Arc::new(desc.layout.clone()),
            topology,
            vertex_strides: vertex_strides.into(),
            required_vertex_slots,
        })
    }
}

/// Descriptor for creating a [`Dx12ComputePipeline`].
pub struct Dx12ComputePipelineDescriptor<'a> {
    pub label: types::Label<'a>,
    pub layout: &'a Dx12PipelineLayout,
    pub module: &'a Dx12ShaderModule,
    pub entry_point: &'a str,
    pub constants: &'a [(&'a str, f64)],
}

pub(crate) struct Dx12ComputePipelineRef<'a> {
    pub(crate) label: types::Label<'a>,
    pub(crate) layout: &'a Dx12PipelineLayout,
    pub(crate) module: Dx12ShaderRef<'a>,
    pub(crate) entry_point: &'a str,
    pub(crate) constants: &'a [(&'a str, f64)],
}

/// Concrete zero-vtable DX12 compute pipeline state (zero retained shader IR).
#[derive(Clone)]
pub struct Dx12ComputePipeline {
    pub raw: ID3D12PipelineState,
    pub layout: Arc<Dx12PipelineLayout>,
}

impl Dx12ComputePipeline {
    #[allow(dead_code)]
    pub(crate) fn new(
        device: &ID3D12Device,
        desc: &Dx12ComputePipelineDescriptor<'_>,
    ) -> Result<Self, Dx12Error> {
        Self::new_with_cache(device, desc, None, &crate::Dx12Compiler::Auto, false, false)
    }

    pub(crate) fn new_with_cache(
        device: &ID3D12Device,
        desc: &Dx12ComputePipelineDescriptor<'_>,
        cache: Option<&Dx12PipelineCache>,
        shader_compiler: &crate::Dx12Compiler,
        is_software: bool,
        allow_parallel_dxil_pso: bool,
    ) -> Result<Self, Dx12Error> {
        let ref_desc = Dx12ComputePipelineRef {
            label: desc.label,
            layout: desc.layout,
            module: Dx12ShaderRef::Module(desc.module),
            entry_point: desc.entry_point,
            constants: desc.constants,
        };
        Self::new_with_cache_ref(
            device,
            &ref_desc,
            cache,
            shader_compiler,
            is_software,
            allow_parallel_dxil_pso,
        )
    }

    pub(crate) fn new_with_cache_ref(
        device: &ID3D12Device,
        desc: &Dx12ComputePipelineRef<'_>,
        cache: Option<&Dx12PipelineCache>,
        shader_compiler: &crate::Dx12Compiler,
        is_software: bool,
        allow_parallel_dxil_pso: bool,
    ) -> Result<Self, Dx12Error> {
        #[cfg(feature = "wgsl-compiler")]
        if let Some(src) = desc.module.wgsl_source()
            && desc
                .module
                .try_resolve_precompiled(desc.entry_point, &desc.layout.bindings, desc.constants)
                .is_none()
        {
            validate_stage_layout(
                desc.label.unwrap_or("ComputePipeline"),
                src,
                crate::wgsl_hooks::HookShaderStage::Compute,
                desc.entry_point,
                desc.layout,
            )?;
        }
        let cs_bytes = desc
            .module
            .resolve_bytecode(
                desc.entry_point,
                ShaderStageKind::Compute,
                &desc.layout.bindings,
                desc.constants,
                shader_compiler,
                is_software,
            )
            .map_err(|e| Dx12Error::InvalidArgument(e.to_string()))?;
        let pso_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            // SAFETY: `desc.layout.raw` outlives `CreateComputePipelineState`.
            pRootSignature: unsafe { borrow_interface_temporarily(&desc.layout.raw) },
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: cs_bytes.as_ptr().cast(),
                BytecodeLength: cs_bytes.len(),
            },
            NodeMask: 0,
            ..Default::default()
        };
        let cache_name = cache.filter(|c| c.is_valid()).map(|_| {
            let digest = hash_compute_pso(&desc.layout.root_signature_hash, &cs_bytes, &pso_desc);
            format_pso_name(&digest)
        });
        let raw: ID3D12PipelineState = {
            let _pso_guard =
                lock_pso_creation_if_needed(allow_parallel_dxil_pso, &[&*cs_bytes]);
            let cached = match (cache, cache_name.as_ref()) {
                (Some(c), Some(name)) => {
                    // SAFETY: `name` is NUL-terminated and all pointers inside `pso_desc` remain
                    // valid through the synchronous `LoadComputePipeline` call.
                    unsafe { c.load_compute(name, &pso_desc) }
                }
                _ => None,
            };
            if let Some(hit) = cached {
                Ok(hit)
            } else {
                // SAFETY: all pointers inside `pso_desc` remain valid through the synchronous FFI call.
                let created = unsafe { device.CreateComputePipelineState(&pso_desc) };
                if let (Ok(pso), Some(c), Some(name)) = (&created, cache, cache_name.as_ref()) {
                    c.store(name, pso);
                }
                created
            }
        }
        .map_err(|e| Dx12Error::from_win("CreateComputePipelineState", &e))?;
        set_debug_name(&raw, desc.label);

        Ok(Self {
            raw,
            layout: Arc::new(desc.layout.clone()),
        })
    }
}

#[cfg(test)]
#[path = "pso_tests.rs"]
mod tests;