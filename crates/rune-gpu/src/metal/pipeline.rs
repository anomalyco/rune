//! Render pipelines: each stage compiled against the layout, vertex buffers described at the
//! top buffer slots (vertex buffer `i` at 30 - i), and the color targets' formats and blending.

#![allow(unsafe_code)]

use std::sync::{Arc, OnceLock, Weak};

use rune_core::sync::Mutex;
use rune_objc::Retained;
use rune_objc::metal::{
    MTLBlendFactor, MTLBlendOperation, MTLColorWriteMask, MTLCullMode, MTLDepthClipMode,
    MTLDepthStencilDescriptor, MTLDepthStencilState, MTLFunction, MTLPipelineOption,
    MTLPixelFormat, MTLPrimitiveTopologyClass, MTLPrimitiveType, MTLRenderPipelineDescriptor,
    MTLRenderPipelineState, MTLStencilDescriptor, MTLStencilOperation, MTLTriangleFillMode,
    MTLVertexDescriptor, MTLVertexStepFunction, MTLWinding,
};


use super::builtin::BuiltinKey;
use super::cache::{ArchiveInner};
use super::format::{compact_pixel_format, try_vertex_format};
use super::layout::{LayoutRaw};
use super::pipeline_check::{MAX_BUFFERS, try_vertex_slot};
use super::resource::{Live, compare};
use super::shader::{CompileError, CompileErrorKind, ResourceBinding};
use super::{Obj, Shared, send_sync};

#[derive(Debug)]
pub(crate) struct RenderPipeline {
    pub(super) shared: Arc<Shared>,
    pub(super) raw: Arc<PipelineRaw>,
}

/// Per-color-attachment-slot compact wide-color pixel format overrides for a Metal render pass.
pub(super) type CompactColorTargets =
    [Option<crate::CompactWideColorFormat>; super::pass::MAX_COLOR_ATTACHMENTS];

/// Borrowed or retained handle to a compiled `MTLRenderPipelineState`, avoiding retain/release
/// traffic on the common non-XR and single-slot-0 XR paths while supporting arbitrary MRT caching.
pub(super) enum PipelineStateRef<'a> {
    Borrowed(&'a MTLRenderPipelineState),
    Owned(Obj<MTLRenderPipelineState>),
}

impl std::ops::Deref for PipelineStateRef<'_> {
    type Target = MTLRenderPipelineState;

    #[inline]
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Borrowed(state) => state,
            Self::Owned(state) => state,
        }
    }
}

/// How `XrSpecializer` obtains vertex/fragment `MTLFunction`s without pinning `builtin_native.metallib`.
#[derive(Debug)]
enum XrFunctions {
    /// Both stages came from `builtin_native.metallib`: functions are detached from `descriptor`
    /// between compiles so `drop_builtin_shader_library()` releases the `MTLLibrary` cleanly.
    Builtin { vs: BuiltinKey, fs: Option<BuiltinKey> },
    /// Non-builtin stages (e.g. passthrough `uber_native.metallib` or custom WGSL) stay attached.
    Retained,
}

/// Outcome of compiling a lazy `BGR10_XR` / `BGR10_XR_sRGB` specialization.
enum XrCompileResult {
    Ready(Obj<MTLRenderPipelineState>),
    /// Transient built-in library reload raced `drop_builtin_shader_library()`; leave slot empty to retry.
    RetryBuiltin,
    /// Permanent compile failure (e.g. Metal rejected the descriptor or builtins were disabled).
    Failed,
}

/// Resolves a precompiled built-in function, retrying once immediately if a concurrent
/// `drop_builtin_shader_library()` invalidated an in-flight load generation (`builtin_lib.rs`).
fn resolve_builtin_fn(shared: &Shared, key: &str) -> Result<Obj<MTLFunction>, bool> {
    for _ in 0..2 {
        if let Some(found) = super::builtin::find(shared, key) {
            return Ok(found.function);
        }
        if !shared.builtin_usable() {
            return Err(false);
        }
    }
    Err(shared.builtin_usable())
}

/// Lazily compiles and caches per-slot 4-byte `BGR10_XR` / `BGR10_XR_sRGB` Metal pipeline states
/// for single-sample pipelines targeting `crate::types::TextureFormat::Rgba16Float` on `Apple3+` devices.
#[derive(Debug)]
pub(super) struct XrSpecializer {
    descriptor: Mutex<Retained<MTLRenderPipelineDescriptor>>,
    functions: XrFunctions,
    /// Weak handle to the `MTLBinaryArchive` cache passed at creation so XR specializations hit
    /// and populate the archive without pinning it past idle `give_back()`.
    cache: Option<Weak<ArchiveInner>>,
    /// Bit `i` is set when color attachment `i` targeted `crate::types::TextureFormat::Rgba16Float`.
    rgba16f_mask: u8,
    /// Fast lock-free cache for `[Some(Bgr10Xr), None, ...]` (populated only on `Ready`).
    slot0_bgr10_xr: OnceLock<Obj<MTLRenderPipelineState>>,
    /// Fast lock-free cache for `[Some(Bgr10XrSrgb), None, ...]` (populated only on `Ready`).
    slot0_bgr10_xr_srgb: OnceLock<Obj<MTLRenderPipelineState>>,
    /// Cache for arbitrary per-slot MRT combinations (e.g. slot 1 XR or multiple XR slots).
    other: Mutex<Vec<(CompactColorTargets, Option<Obj<MTLRenderPipelineState>>)>>,
}

impl XrSpecializer {
    fn new(
        descriptor: Retained<MTLRenderPipelineDescriptor>,
        functions: XrFunctions,
        cache: Option<Weak<ArchiveInner>>,
        rgba16f_mask: u8,
    ) -> Self {
        Self {
            descriptor: Mutex::new(descriptor),
            functions,
            cache,
            rgba16f_mask,
            slot0_bgr10_xr: OnceLock::new(),
            slot0_bgr10_xr_srgb: OnceLock::new(),
            other: Mutex::new(Vec::new()),
        }
    }

    fn compile(&self, shared: &Shared, key: CompactColorTargets) -> XrCompileResult {
        let desc = self.descriptor.lock();
        if let XrFunctions::Builtin { vs, fs } = &self.functions {
            let vs_fn = match resolve_builtin_fn(shared, vs) {
                Ok(f) => f,
                Err(retry) => return if retry { XrCompileResult::RetryBuiltin } else { XrCompileResult::Failed },
            };
            let fs_fn = match fs.as_deref() {
                Some(k) => match resolve_builtin_fn(shared, k) {
                    Ok(f) => Some(f),
                    Err(retry) => return if retry { XrCompileResult::RetryBuiltin } else { XrCompileResult::Failed },
                },
                None => None,
            };
            desc.set_vertex_function(Some(&vs_fn));
            desc.set_fragment_function(fs_fn.as_deref());
        }
        for (i, slot_xr) in key.iter().enumerate() {
            if (self.rgba16f_mask & (1u8 << i)) != 0 {
                // SAFETY: `i` was validated `< fragment.targets.len() <= max_targets <= 8` at creation.
                let attachment = unsafe { desc.color_attachments().object_at_indexed_subscript(i) };
                let mtl_fmt = match slot_xr {
                    Some(compact) => compact_pixel_format(*compact),
                    None => MTLPixelFormat::RGBA16Float,
                };
                attachment.set_pixel_format(mtl_fmt);
            }
        }
        let make = |options| {
            shared
                .device
                .new_render_pipeline_state(&desc, options, None)
        };
        let compiled = match self.cache.as_ref().and_then(Weak::upgrade) {
            Some(archive) => archive
                .make(
                    |archives| {
                        // SAFETY: `archives` holds a live `MTLBinaryArchive` element.
                        unsafe { desc.set_binary_archives(Some(archives)) };
                    },
                    |a| a.add_render_pipeline_functions(&desc).is_ok(),
                    make,
                )
                .ok()
                .map(|(state, _)| state),
            None => make(MTLPipelineOption::empty()).ok(),
        };
        if super::os_at_least((11, 0, 0), (14, 0, 0), (14, 0, 0), (1, 0, 0)) {
            // SAFETY: clearing `binaryArchives` to `nil` is always valid.
            unsafe { desc.set_binary_archives(None) };
        }
        if matches!(self.functions, XrFunctions::Builtin { .. }) {
            desc.set_vertex_function(None);
            desc.set_fragment_function(None);
        }
        match compiled {
            Some(state) => XrCompileResult::Ready(state),
            None => XrCompileResult::Failed,
        }
    }
}


#[derive(Debug)]
pub(crate) struct PipelineRaw {
    /// Owning logical `MetalDevice` identity (`Shared::device_id`).
    pub(super) device_id: usize,
    /// `None` when pipeline creation failed inside an active wgpu error scope.
    pub(super) state: Option<Obj<MTLRenderPipelineState>>,
    /// Present only for valid pipelines targeting `Rgba16Float` on `Apple3+` devices.
    pub(super) xr: Option<Box<XrSpecializer>>,
    pub(super) depth_stencil: Option<(Obj<MTLDepthStencilState>, crate::types::DepthBiasState)>,
    pub(super) layout: Arc<LayoutRaw>,
    pub(super) primitive: MTLPrimitiveType,
    pub(super) cull: MTLCullMode,
    pub(super) winding: MTLWinding,
    pub(super) fill: MTLTriangleFillMode,
    pub(super) depth_clip: MTLDepthClipMode,
    /// Attachment formats and sample count for render-bundle compatibility checks.
    pub(super) pass_context: super::pass::PassContext,
    pub(super) writes_depth: bool,
    pub(super) writes_stencil: bool,
    /// Bit `i` is set when vertex buffer slot `i` is declared on this pipeline.
    pub(super) required_vertex_slots: u32,
    /// Per stage, the `(binding, array_index)` entries whose lengths its sizes buffer holds.
    pub(super) sized: [Vec<(ResourceBinding, u32)>; 2],
    pub(super) _live: Option<Live>,
}
send_sync!(PipelineRaw);

impl PipelineRaw {
    /// Returns the `MTLRenderPipelineState` matching per-slot `compact_targets`: the base `state`
    /// when no `Rgba16Float` target slot binds a compact XR attachment, or a lazily compiled and
    /// cached per-slot `BGR10_XR` / `BGR10_XR_sRGB` specialization that rewrites only the exact
    /// `Rgba16Float` slots bound to XR targets while keeping FP16 offscreen slots as `RGBA16Float`.
    pub(super) fn state_for_target<'a>(
        &'a self,
        shared: impl FnOnce() -> Arc<Shared>,
        compact_targets: CompactColorTargets,
    ) -> Option<PipelineStateRef<'a>> {
        if compact_targets == [None; super::pass::MAX_COLOR_ATTACHMENTS] {
            return self.state.as_deref().map(PipelineStateRef::Borrowed);
        }
        let Some(xr) = self.xr.as_deref() else {
            return self.state.as_deref().map(PipelineStateRef::Borrowed);
        };
        let mut key = [None; super::pass::MAX_COLOR_ATTACHMENTS];
        let mut any = false;
        for (i, slot_xr) in compact_targets.iter().copied().enumerate() {
            if (xr.rgba16f_mask & (1u8 << i)) != 0 && slot_xr.is_some() {
                key[i] = slot_xr;
                any = true;
            }
        }
        if !any {
            return self.state.as_deref().map(PipelineStateRef::Borrowed);
        }
        if key[1..].iter().all(Option::is_none)
            && let Some(compact) = key[0]
        {
            let slot = match compact {
                crate::CompactWideColorFormat::Bgr10Xr => &xr.slot0_bgr10_xr,
                crate::CompactWideColorFormat::Bgr10XrSrgb => &xr.slot0_bgr10_xr_srgb,
            };
            if let Some(cached) = slot.get() {
                return Some(PipelineStateRef::Borrowed(cached));
            }
            let shared = shared();
            return match xr.compile(&shared, key) {
                XrCompileResult::Ready(state) => {
                    slot.set(state).ok();
                    slot.get().map(|s| PipelineStateRef::Borrowed(s))
                }
                XrCompileResult::RetryBuiltin | XrCompileResult::Failed => None,
            };
        }
        if let Some((_, cached)) = xr.other.lock().iter().find(|(k, _)| *k == key) {
            return cached.clone().map(PipelineStateRef::Owned);
        }
        let shared = shared();
        let compiled = xr.compile(&shared, key);
        let mut other = xr.other.lock();
        if let Some((_, cached)) = other.iter().find(|(k, _)| *k == key) {
            return cached.clone().map(PipelineStateRef::Owned);
        }
        match compiled {
            XrCompileResult::Ready(state) => {
                other.push((key, Some(state.clone())));
                Some(PipelineStateRef::Owned(state))
            }
            XrCompileResult::RetryBuiltin => None,
            XrCompileResult::Failed => {
                other.push((key, None));
                None
            }
        }
    }
}

#[track_caller]
pub(super) fn vertex_slot(index: u32) -> usize {
    try_vertex_slot(index).expect("Metal vertex buffer slot out of bounds (must be < 31)")
}

fn blend_factor(factor: crate::types::BlendFactor) -> MTLBlendFactor {
    use MTLBlendFactor as M;
    use crate::types::BlendFactor as B;
    match factor {
        B::Zero => M::Zero,
        B::One => M::One,
        B::Src => M::SourceColor,
        B::OneMinusSrc => M::OneMinusSourceColor,
        B::SrcAlpha => M::SourceAlpha,
        B::OneMinusSrcAlpha => M::OneMinusSourceAlpha,
        B::Dst => M::DestinationColor,
        B::OneMinusDst => M::OneMinusDestinationColor,
        B::DstAlpha => M::DestinationAlpha,
        B::OneMinusDstAlpha => M::OneMinusDestinationAlpha,
        B::SrcAlphaSaturated => M::SourceAlphaSaturated,
        B::Constant => M::BlendColor,
        B::OneMinusConstant => M::OneMinusBlendColor,
        B::Src1 => M::Source1Color,
        B::OneMinusSrc1 => M::OneMinusSource1Color,
        B::Src1Alpha => M::Source1Alpha,
        B::OneMinusSrc1Alpha => M::OneMinusSource1Alpha,
    }
}

fn blend_operation(operation: crate::types::BlendOperation) -> MTLBlendOperation {
    match operation {
        crate::types::BlendOperation::Add => MTLBlendOperation::Add,
        crate::types::BlendOperation::Subtract => MTLBlendOperation::Subtract,
        crate::types::BlendOperation::ReverseSubtract => MTLBlendOperation::ReverseSubtract,
        crate::types::BlendOperation::Min => MTLBlendOperation::Min,
        crate::types::BlendOperation::Max => MTLBlendOperation::Max,
    }
}

fn write_mask(writes: crate::types::ColorWrites) -> MTLColorWriteMask {
    let mut mask = MTLColorWriteMask::None;
    if writes.contains(crate::types::ColorWrites::RED) { mask |= MTLColorWriteMask::Red; }
    if writes.contains(crate::types::ColorWrites::GREEN) { mask |= MTLColorWriteMask::Green; }
    if writes.contains(crate::types::ColorWrites::BLUE) { mask |= MTLColorWriteMask::Blue; }
    if writes.contains(crate::types::ColorWrites::ALPHA) { mask |= MTLColorWriteMask::Alpha; }
    mask
}

fn topology(topology: crate::types::PrimitiveTopology) -> (MTLPrimitiveTopologyClass, MTLPrimitiveType) {
    use crate::types::PrimitiveTopology as T;
    match topology {
        T::PointList => (MTLPrimitiveTopologyClass::Point, MTLPrimitiveType::Point),
        T::LineList => (MTLPrimitiveTopologyClass::Line, MTLPrimitiveType::Line),
        T::LineStrip => (MTLPrimitiveTopologyClass::Line, MTLPrimitiveType::LineStrip),
        T::TriangleList => (MTLPrimitiveTopologyClass::Triangle, MTLPrimitiveType::Triangle),
        T::TriangleStrip => (MTLPrimitiveTopologyClass::Triangle, MTLPrimitiveType::TriangleStrip),
    }
}

fn vertex_descriptor(
    buffers: &[Option<crate::types::VertexBufferLayout<'_>>],
) -> Result<Option<Retained<MTLVertexDescriptor>>, String> {
    if buffers.len() > MAX_BUFFERS {
        return Err(super::unsupported_message(format_args!("more than {MAX_BUFFERS} vertex buffers")));
    }
    if buffers.iter().all(Option::is_none) { return Ok(None) }
    for vb in buffers.iter().flatten() {
        for a in vb.attributes {
            if a.shader_location as usize >= MAX_BUFFERS {
                return Err(super::unsupported_message(format_args!("vertex attribute location {}", a.shader_location)));
            }
            if try_vertex_format(a.format).is_none() {
                return Err(super::unsupported_message(format_args!("vertex format {:?}", a.format)));
            }
        }
    }
    let d = MTLVertexDescriptor::new();
    for (i, vb) in buffers.iter().enumerate() {
        let Some(vb) = vb else { continue };
        let slot = vertex_slot(i as u32);
        // SAFETY: `buffers.len() <= MAX_BUFFERS` and every `a.shader_location < MAX_BUFFERS`, checked above.
        unsafe {
            let layout = d.layouts().object_at_indexed_subscript(slot);
            if vb.array_stride == 0 {
                let stride = vb.attributes.iter().map(|a| a.offset + a.format.size()).max().unwrap_or(0);
                layout.set_stride(stride.next_multiple_of(4) as usize);
                layout.set_step_function(MTLVertexStepFunction::Constant);
                layout.set_step_rate(0);
            } else {
                layout.set_stride(vb.array_stride as usize);
                layout.set_step_function(match vb.step_mode {
                    crate::types::VertexStepMode::Vertex => MTLVertexStepFunction::PerVertex,
                    crate::types::VertexStepMode::Instance => MTLVertexStepFunction::PerInstance,
                });
            }
            for a in vb.attributes {
                let Some(fmt) = try_vertex_format(a.format) else { continue };
                let attribute = d.attributes().object_at_indexed_subscript(a.shader_location as usize);
                attribute.set_format(fmt);
                attribute.set_buffer_index(slot);
                attribute.set_offset(a.offset as usize);
            }
        }
    }
    Ok(Some(d))
}

fn stencil_op(op: crate::types::StencilOperation) -> MTLStencilOperation {
    use MTLStencilOperation as M;
    use crate::types::StencilOperation as S;
    match op {
        S::Keep => M::Keep,
        S::Zero => M::Zero,
        S::Replace => M::Replace,
        S::Invert => M::Invert,
        S::IncrementClamp => M::IncrementClamp,
        S::DecrementClamp => M::DecrementClamp,
        S::IncrementWrap => M::IncrementWrap,
        S::DecrementWrap => M::DecrementWrap,
    }
}

fn stencil_descriptor(face: &crate::types::StencilFaceState, read_mask: u32, write_mask: u32) -> Retained<MTLStencilDescriptor> {
    let d = MTLStencilDescriptor::new();
    d.set_stencil_compare_function(compare(face.compare));
    d.set_read_mask(read_mask);
    d.set_write_mask(write_mask);
    d.set_stencil_failure_operation(stencil_op(face.fail_op));
    d.set_depth_failure_operation(stencil_op(face.depth_fail_op));
    d.set_depth_stencil_pass_operation(stencil_op(face.pass_op));
    d
}

fn depth_stencil_descriptor(state: &crate::types::DepthStencilState) -> Retained<MTLDepthStencilDescriptor> {
    let d = MTLDepthStencilDescriptor::new();
    d.set_depth_compare_function(compare(state.depth_compare.unwrap_or(crate::types::CompareFunction::Always)));
    d.set_depth_write_enabled(state.depth_write_enabled.unwrap_or(false));
    let s = &state.stencil;
    if s.is_enabled() {
        let front = stencil_descriptor(&s.front, s.read_mask, s.write_mask);
        let back = stencil_descriptor(&s.back, s.read_mask, s.write_mask);
        d.set_front_face_stencil(Some(&front));
        d.set_back_face_stencil(Some(&back));
    }
    d
}

/// Routes a pipeline creation error to the active error scope or uncaptured handler.
pub(super) fn report_pipeline_error(shared: &Shared, label: &str, error: CompileError) {
    let (is_validation, text) = match error.into_kind() {
        CompileErrorKind::Validation(msg) => (true, msg),
        CompileErrorKind::Internal(msg) => (false, msg),
    };
    let msg = format!("{label}: {text}");
    if is_validation || !shared.capture_error(crate::types::ErrorFilter::Internal, msg.clone()) {
        shared.report(crate::types::ErrorFilter::Validation, msg);
    }
}
