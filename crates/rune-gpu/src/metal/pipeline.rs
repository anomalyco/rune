//! Render pipelines: each stage compiled against the layout, vertex buffers described at the
//! top buffer slots (vertex buffer `i` at 30 - i), and the color targets' formats and blending.

#![allow(unsafe_code)]

use std::sync::{Arc, OnceLock, Weak};

use objc2::rc::Retained;
use rune_core::sync::Mutex;
use objc2::runtime::ProtocolObject;
use objc2_foundation::{NSArray, NSError};
#[cfg(debug_assertions)]
use objc2_foundation::NSString;
use objc2_metal::{
    MTLBinaryArchive, MTLBlendFactor, MTLBlendOperation, MTLColorWriteMask, MTLCullMode, MTLDepthClipMode, MTLDepthStencilDescriptor,
    MTLDepthStencilState, MTLDevice, MTLPipelineOption, MTLPixelFormat, MTLPrimitiveTopologyClass, MTLPrimitiveType, MTLRenderPipelineDescriptor,
    MTLRenderPipelineState, MTLStencilDescriptor, MTLStencilOperation, MTLTriangleFillMode, MTLVertexDescriptor,
    MTLVertexStepFunction, MTLWinding,
};
use wgpu::custom::*;


use super::cache::{ArchiveInner, PipelineCache};
use super::derive::{self, Use};
use super::format::{compact_pixel_format, try_pixel_format, try_vertex_format};
use super::layout::{LayoutRaw, PipelineLayout};
use super::resource::{Live, compare};
use super::shader::{CompileError, CompileErrorKind, Point, ResourceBinding, ShaderModule, ShaderStage, Stage, compile};
use super::{Obj, Shared, send_sync};

/// Metal's buffer slots per stage; vertex buffers count down from the last.
const MAX_BUFFERS: usize = 31;

#[derive(Debug)]
pub(crate) struct RenderPipeline {
    pub(super) shared: Arc<Shared>,
    pub(super) raw: Arc<PipelineRaw>,
}

/// Per-color-attachment-slot compact wide-color pixel format overrides for a Metal render pass.
pub(super) type CompactColorTargets =
    [Option<crate::CompactWideColorFormat>; crate::bundle_check::MAX_COLOR_ATTACHMENTS];

/// Borrowed or retained handle to a compiled `MTLRenderPipelineState`, avoiding retain/release
/// traffic on the common non-XR and single-slot-0 XR paths while supporting arbitrary MRT caching.
pub(super) enum PipelineStateRef<'a> {
    Borrowed(&'a ProtocolObject<dyn MTLRenderPipelineState>),
    Owned(Obj<dyn MTLRenderPipelineState>),
}

impl std::ops::Deref for PipelineStateRef<'_> {
    type Target = ProtocolObject<dyn MTLRenderPipelineState>;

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
    Builtin { vs: Box<str>, fs: Option<Box<str>> },
    /// Non-builtin stages (e.g. passthrough `uber_native.metallib` or custom WGSL) stay attached.
    Retained,
}

/// Outcome of compiling a lazy `BGR10_XR` / `BGR10_XR_sRGB` specialization.
enum XrCompileResult {
    Ready(Obj<dyn MTLRenderPipelineState>),
    /// Transient built-in library reload raced `drop_builtin_shader_library()`; leave slot empty to retry.
    RetryBuiltin,
    /// Permanent compile failure (e.g. Metal rejected the descriptor or builtins were disabled).
    Failed,
}

/// Resolves a precompiled built-in function, retrying once immediately if a concurrent
/// `drop_builtin_shader_library()` invalidated an in-flight load generation (`builtin_lib.rs`).
fn resolve_builtin_fn(shared: &Shared, key: &str) -> Result<Obj<dyn objc2_metal::MTLFunction>, bool> {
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
/// for single-sample pipelines targeting `wgpu::TextureFormat::Rgba16Float` on `Apple3+` devices.
#[derive(Debug)]
pub(super) struct XrSpecializer {
    descriptor: Mutex<Retained<MTLRenderPipelineDescriptor>>,
    functions: XrFunctions,
    /// Weak handle to the `MTLBinaryArchive` cache passed at creation so XR specializations hit
    /// and populate the archive without pinning it past idle `give_back()`.
    cache: Option<Weak<ArchiveInner>>,
    /// Bit `i` is set when color attachment `i` targeted `wgpu::TextureFormat::Rgba16Float`.
    rgba16f_mask: u8,
    /// Fast lock-free cache for `[Some(Bgr10Xr), None, ...]` (populated only on `Ready`).
    slot0_bgr10_xr: OnceLock<Obj<dyn MTLRenderPipelineState>>,
    /// Fast lock-free cache for `[Some(Bgr10XrSrgb), None, ...]` (populated only on `Ready`).
    slot0_bgr10_xr_srgb: OnceLock<Obj<dyn MTLRenderPipelineState>>,
    /// Cache for arbitrary per-slot MRT combinations (e.g. slot 1 XR or multiple XR slots).
    other: Mutex<Vec<(CompactColorTargets, Option<Obj<dyn MTLRenderPipelineState>>)>>,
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
            desc.setVertexFunction(Some(&vs_fn));
            desc.setFragmentFunction(fs_fn.as_deref());
        }
        for (i, slot_xr) in key.iter().enumerate() {
            if (self.rgba16f_mask & (1u8 << i)) != 0 {
                // SAFETY: `i` was validated `< fragment.targets.len() <= max_targets <= 8` at creation.
                let attachment = unsafe { desc.colorAttachments().objectAtIndexedSubscript(i) };
                let mtl_fmt = match slot_xr {
                    Some(compact) => compact_pixel_format(*compact),
                    None => MTLPixelFormat::RGBA16Float,
                };
                attachment.setPixelFormat(mtl_fmt);
            }
        }
        let make = |options| {
            shared
                .device
                .newRenderPipelineStateWithDescriptor_options_reflection_error(&desc, options, None)
        };
        let compiled = match self.cache.as_ref().and_then(Weak::upgrade) {
            Some(archive) => archive
                .make(
                    |archives| desc.setBinaryArchives(Some(archives)),
                    |a| a.addRenderPipelineFunctionsWithDescriptor_error(&desc).is_ok(),
                    make,
                )
                .ok()
                .map(|(state, _)| state),
            None => make(MTLPipelineOption::empty()).ok(),
        };
        if objc2::available!(macos = 11.0, ios = 14.0, tvos = 14.0, visionos = 1.0) {
            desc.setBinaryArchives(None);
        }
        if matches!(self.functions, XrFunctions::Builtin { .. }) {
            desc.setVertexFunction(None);
            desc.setFragmentFunction(None);
        }
        match compiled {
            Some(state) => XrCompileResult::Ready(state),
            None => XrCompileResult::Failed,
        }
    }
}

fn stage_builtin_key(
    stage: &Stage<'_>,
    layout: &LayoutRaw,
    stage_index: usize,
    points: bool,
) -> Option<Box<str>> {
    if layout.has_binding_arrays() {
        return None;
    }
    let ShaderModule::Naga(ir) = stage.module.as_custom::<ShaderModule>()? else {
        return None;
    };
    let point = Point {
        kind: stage.kind,
        entry: stage.entry,
        constants: stage.constants,
    };
    Some(super::builtin::key(ir, &point, &layout.stages[stage_index], points).into_boxed_str())
}

#[derive(Debug)]
pub(crate) struct PipelineRaw {
    /// `None` when pipeline creation failed inside an active wgpu error scope.
    pub(super) state: Option<Obj<dyn MTLRenderPipelineState>>,
    /// Present only for valid pipelines targeting `Rgba16Float` on `Apple3+` devices.
    pub(super) xr: Option<Box<XrSpecializer>>,
    pub(super) depth_stencil: Option<(Obj<dyn MTLDepthStencilState>, wgpu::DepthBiasState)>,
    pub(super) layout: Arc<LayoutRaw>,
    pub(super) primitive: MTLPrimitiveType,
    pub(super) cull: MTLCullMode,
    pub(super) winding: MTLWinding,
    pub(super) fill: MTLTriangleFillMode,
    pub(super) depth_clip: MTLDepthClipMode,
    /// Attachment formats and sample count for render-bundle compatibility checks.
    pub(super) pass_context: crate::bundle_check::PassContext,
    pub(super) writes_depth: bool,
    pub(super) writes_stencil: bool,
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
        if compact_targets == [None; crate::bundle_check::MAX_COLOR_ATTACHMENTS] {
            return self.state.as_deref().map(PipelineStateRef::Borrowed);
        }
        let Some(xr) = self.xr.as_deref() else {
            return self.state.as_deref().map(PipelineStateRef::Borrowed);
        };
        let mut key = [None; crate::bundle_check::MAX_COLOR_ATTACHMENTS];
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

pub(super) fn vertex_slot(index: u32) -> usize { MAX_BUFFERS - 1 - index as usize }

/// Resolves an explicit pipeline layout or derives one from `uses`.
/// Returns `Ok(None)` when the caller passed an already-invalid layout (do not re-report).
pub(super) fn resolve_or_derive_layout<'a>(shared: &Shared, layout: Option<&wgpu::PipelineLayout>, uses: impl IntoIterator<Item = Use<'a>>) -> Result<Option<Arc<LayoutRaw>>, CompileError> {
    match layout {
        Some(layout) => match layout.as_custom::<PipelineLayout>() {
            Some(pl) if pl.raw.invalid => Ok(None),
            Some(pl) => Ok(Some(pl.raw.clone())),
            None => Err(CompileError::validation("pipeline layout does not belong to Rune's Metal backend")),
        },
        None => {
            let uses: Vec<_> = uses.into_iter().collect();
            derive::layout(&uses, shared.device_features, shared.binding_array_limits, shared.ray_query_limits).map(Some).map_err(CompileError::validation)
        }
    }
}

/// Builds a Metal pipeline state (using `cache` when present), disabling precompiled builtins and
/// recompiling once from WGSL if `used_builtin` was true and the first build failed.
pub(super) fn make_state_with_builtin_retry<T>(
    shared: &Shared, cache: Option<&wgpu::PipelineCache>, used_builtin: bool,
    set_archives: impl Fn(&NSArray<ProtocolObject<dyn MTLBinaryArchive>>),
    add_to_archive: impl Fn(&ProtocolObject<dyn MTLBinaryArchive>) -> bool,
    make: impl Fn(MTLPipelineOption) -> Result<T, Retained<NSError>>,
    recompile: impl FnOnce() -> Result<(), CompileError>,
) -> Result<T, CompileError> {
    let attempt = || match PipelineCache::of(cache) {
        Some(cache) => cache.make(&set_archives, &add_to_archive, &make),
        None => make(MTLPipelineOption::empty()),
    }.map_err(|e| e.localizedDescription().to_string());
    match attempt() {
        Ok(state) => Ok(state),
        Err(err) if used_builtin => {
            shared.disable_builtin();
            recompile()?;
            attempt().map_err(|retry_err| CompileError::internal(format!("{retry_err} (after builtin metallib failed: {err})")))
        }
        Err(err) => Err(CompileError::internal(err)),
    }
}

/// Routes a pipeline creation error to the active error scope or uncaptured handler.
pub(super) fn report_pipeline_error(shared: &Shared, label: &str, error: CompileError) {
    let (is_validation, text) = match error.into_kind() {
        CompileErrorKind::Validation(msg) => (true, msg),
        CompileErrorKind::Internal(msg) => (false, msg),
    };
    let msg = format!("{label}: {text}");
    if is_validation || !shared.capture_error(wgpu::ErrorFilter::Internal, msg.clone()) {
        shared.report(wgpu::ErrorFilter::Validation, msg);
    }
}

fn attachment_format(format: wgpu::TextureFormat, kind: &str) -> Result<MTLPixelFormat, CompileError> {
    if format.is_compressed() {
        return Err(CompileError::validation(format!("compressed texture format {format:?} cannot be used as a {kind} attachment")));
    }
    try_pixel_format(format).ok_or_else(|| CompileError::validation(super::unsupported_message(format_args!("texture format {format:?}"))))
}

fn blend_factor(factor: wgpu::BlendFactor) -> MTLBlendFactor {
    use MTLBlendFactor as M;
    use wgpu::BlendFactor as B;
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

fn blend_operation(operation: wgpu::BlendOperation) -> MTLBlendOperation {
    match operation {
        wgpu::BlendOperation::Add => MTLBlendOperation::Add,
        wgpu::BlendOperation::Subtract => MTLBlendOperation::Subtract,
        wgpu::BlendOperation::ReverseSubtract => MTLBlendOperation::ReverseSubtract,
        wgpu::BlendOperation::Min => MTLBlendOperation::Min,
        wgpu::BlendOperation::Max => MTLBlendOperation::Max,
    }
}

fn write_mask(writes: wgpu::ColorWrites) -> MTLColorWriteMask {
    let mut mask = MTLColorWriteMask::None;
    mask.set(MTLColorWriteMask::Red, writes.contains(wgpu::ColorWrites::RED));
    mask.set(MTLColorWriteMask::Green, writes.contains(wgpu::ColorWrites::GREEN));
    mask.set(MTLColorWriteMask::Blue, writes.contains(wgpu::ColorWrites::BLUE));
    mask.set(MTLColorWriteMask::Alpha, writes.contains(wgpu::ColorWrites::ALPHA));
    mask
}

fn topology(topology: wgpu::PrimitiveTopology) -> (MTLPrimitiveTopologyClass, MTLPrimitiveType) {
    use wgpu::PrimitiveTopology as T;
    match topology {
        T::PointList => (MTLPrimitiveTopologyClass::Point, MTLPrimitiveType::Point),
        T::LineList => (MTLPrimitiveTopologyClass::Line, MTLPrimitiveType::Line),
        T::LineStrip => (MTLPrimitiveTopologyClass::Line, MTLPrimitiveType::LineStrip),
        T::TriangleList => (MTLPrimitiveTopologyClass::Triangle, MTLPrimitiveType::Triangle),
        T::TriangleStrip => (MTLPrimitiveTopologyClass::Triangle, MTLPrimitiveType::TriangleStrip),
    }
}

fn vertex_descriptor(
    buffers: &[Option<wgpu::VertexBufferLayout<'_>>],
) -> Result<Option<objc2::rc::Retained<MTLVertexDescriptor>>, String> {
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
            let layout = d.layouts().objectAtIndexedSubscript(slot);
            if vb.array_stride == 0 {
                let stride = vb.attributes.iter().map(|a| a.offset + a.format.size()).max().unwrap_or(0);
                layout.setStride(stride.next_multiple_of(4) as usize);
                layout.setStepFunction(MTLVertexStepFunction::Constant);
                layout.setStepRate(0);
            } else {
                layout.setStride(vb.array_stride as usize);
                layout.setStepFunction(match vb.step_mode {
                    wgpu::VertexStepMode::Vertex => MTLVertexStepFunction::PerVertex,
                    wgpu::VertexStepMode::Instance => MTLVertexStepFunction::PerInstance,
                });
            }
            for a in vb.attributes {
                let Some(fmt) = try_vertex_format(a.format) else { continue };
                let attribute = d.attributes().objectAtIndexedSubscript(a.shader_location as usize);
                attribute.setFormat(fmt);
                attribute.setBufferIndex(slot);
                attribute.setOffset(a.offset as usize);
            }
        }
    }
    Ok(Some(d))
}

fn stencil_op(op: wgpu::StencilOperation) -> MTLStencilOperation {
    use MTLStencilOperation as M;
    use wgpu::StencilOperation as S;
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

fn stencil_descriptor(face: &wgpu::StencilFaceState, read_mask: u32, write_mask: u32) -> Retained<MTLStencilDescriptor> {
    let d = MTLStencilDescriptor::new();
    d.setStencilCompareFunction(compare(face.compare));
    d.setReadMask(read_mask);
    d.setWriteMask(write_mask);
    d.setStencilFailureOperation(stencil_op(face.fail_op));
    d.setDepthFailureOperation(stencil_op(face.depth_fail_op));
    d.setDepthStencilPassOperation(stencil_op(face.pass_op));
    d
}

fn depth_stencil_descriptor(state: &wgpu::DepthStencilState) -> Retained<MTLDepthStencilDescriptor> {
    let d = MTLDepthStencilDescriptor::new();
    d.setDepthCompareFunction(compare(state.depth_compare.unwrap_or(wgpu::CompareFunction::Always)));
    d.setDepthWriteEnabled(state.depth_write_enabled.unwrap_or(false));
    let s = &state.stencil;
    if s.is_enabled() {
        let front = stencil_descriptor(&s.front, s.read_mask, s.write_mask);
        let back = stencil_descriptor(&s.back, s.read_mask, s.write_mask);
        d.setFrontFaceStencil(Some(&front));
        d.setBackFaceStencil(Some(&back));
    }
    d
}

pub(super) fn create(shared: &Arc<Shared>, desc: &wgpu::RenderPipelineDescriptor<'_>) -> RenderPipeline {
    let label = desc.label.unwrap_or("pipeline");
    let (class, primitive) = topology(desc.primitive.topology);
    let points = class == MTLPrimitiveTopologyClass::Point;
    let vertex_use = Use { module: desc.vertex.module, entry: desc.vertex.entry_point, kind: ShaderStage::Vertex };
    let fragment_use = desc.fragment.as_ref().map(|f| Use { module: f.module, entry: f.entry_point, kind: ShaderStage::Fragment });
    let max_targets = shared.max_color_attachments;
    type Built = (Obj<dyn MTLRenderPipelineState>, Option<Box<XrSpecializer>>, Option<(Obj<dyn MTLDepthStencilState>, wgpu::DepthBiasState)>, [Vec<(ResourceBinding, u32)>; 2]);
    // A layout derived from the shaders can fail like the pipeline: both go to the error scope.
    let built = resolve_or_derive_layout(shared, desc.layout, [Some(vertex_use), fragment_use].into_iter().flatten()).and_then(|layout| {
        let Some(layout) = layout else { return Ok(None) };
        let d = MTLRenderPipelineDescriptor::new();
        #[cfg(debug_assertions)]
        if let Some(label) = desc.label { d.setLabel(Some(&NSString::from_str(label))); }
        (|| -> Result<Built, CompileError> {
            let vertex = Stage { module: desc.vertex.module, entry: desc.vertex.entry_point, constants: desc.vertex.compilation_options.constants, kind: ShaderStage::Vertex };
            let fragment_stage = desc.fragment.as_ref().map(|f| Stage {
                module: f.module, entry: f.entry_point, constants: f.compilation_options.constants, kind: ShaderStage::Fragment,
            });
            let compile_stages = |sized: &mut [Vec<(ResourceBinding, u32)>; 2]| -> Result<(bool, bool), CompileError> {
                let vs = compile(shared, &vertex, &layout, 0, points)?;
                let vs_builtin = vs.from_builtin;
                d.setVertexFunction(Some(&vs.function));
                sized[0] = vs.sized;
                let fs_builtin = if let Some(stage) = &fragment_stage {
                    let fs = compile(shared, stage, &layout, 1, points)?;
                    d.setFragmentFunction(Some(&fs.function));
                    sized[1] = fs.sized;
                    fs.from_builtin
                } else {
                    true
                };
                Ok((vs_builtin || (fragment_stage.is_some() && fs_builtin), vs_builtin && fs_builtin))
            };
            let mut sized = [Vec::new(), Vec::new()];
            let (used_builtin, mut all_builtin) = compile_stages(&mut sized)?;
            let mut rgba16f_mask = 0u8;
            if let Some(fragment) = &desc.fragment {
                if fragment.targets.len() > max_targets {
                    return Err(CompileError::validation(super::unsupported_message(format_args!("more than {max_targets} color targets"))));
                }
                for (i, target) in fragment.targets.iter().enumerate() {
                    // SAFETY: `i < fragment.targets.len() <= max_targets <= 8`, within Metal's color attachment array.
                    let attachment = unsafe { d.colorAttachments().objectAtIndexedSubscript(i) };
                    let Some(target) = target else { attachment.setPixelFormat(MTLPixelFormat::Invalid); continue };
                    if target.format == wgpu::TextureFormat::Rgba16Float && i < 8 {
                        rgba16f_mask |= 1u8 << i;
                    }
                    attachment.setPixelFormat(attachment_format(target.format, "color")?);
                    attachment.setWriteMask(write_mask(target.write_mask));
                    if let Some(blend) = target.blend {
                        attachment.setBlendingEnabled(true);
                        attachment.setRgbBlendOperation(blend_operation(blend.color.operation));
                        attachment.setSourceRGBBlendFactor(blend_factor(blend.color.src_factor));
                        attachment.setDestinationRGBBlendFactor(blend_factor(blend.color.dst_factor));
                        attachment.setAlphaBlendOperation(blend_operation(blend.alpha.operation));
                        attachment.setSourceAlphaBlendFactor(blend_factor(blend.alpha.src_factor));
                        attachment.setDestinationAlphaBlendFactor(blend_factor(blend.alpha.dst_factor));
                    }
                }
            } else if desc.depth_stencil.is_none() {
                // Metal validation requires at least one attachment pixel format on attachmentless pipelines.
                d.setDepthAttachmentPixelFormat(MTLPixelFormat::Depth32Float);
            }
            let depth_stencil = match &desc.depth_stencil {
                Some(ds) => {
                    let fmt = attachment_format(ds.format, "depth-stencil")?;
                    if ds.format.has_depth_aspect() { d.setDepthAttachmentPixelFormat(fmt); }
                    if ds.format.has_stencil_aspect() { d.setStencilAttachmentPixelFormat(fmt); }
                    let ds_desc = depth_stencil_descriptor(ds);
                    let ds_state = shared.device.newDepthStencilStateWithDescriptor(&ds_desc)
                        .ok_or_else(|| CompileError::internal("Metal refused depth stencil state"))?;
                    Some((ds_state, ds.bias))
                }
                None => None,
            };
            let vdesc = vertex_descriptor(desc.vertex.buffers).map_err(CompileError::validation)?;
            d.setVertexDescriptor(vdesc.as_deref());
            // SAFETY: the class matches the primitive type every draw with this pipeline uses.
            unsafe { d.setInputPrimitiveTopology(class) };
            d.setRasterSampleCount(desc.multisample.count.max(1) as usize);
            d.setAlphaToCoverageEnabled(desc.multisample.alpha_to_coverage_enabled);
            let state = make_state_with_builtin_retry(
                shared, desc.cache, used_builtin,
                |archives| d.setBinaryArchives(Some(archives)),
                |archive| archive.addRenderPipelineFunctionsWithDescriptor_error(&d).is_ok(),
                |options| shared.device.newRenderPipelineStateWithDescriptor_options_reflection_error(&d, options, None),
                || {
                    let (_, rebuilt_all_builtin) = compile_stages(&mut sized)?;
                    all_builtin = rebuilt_all_builtin;
                    Ok(())
                },
            )?;
            let xr = if shared.supports_bgr10_xr && rgba16f_mask != 0 && desc.multisample.count.max(1) == 1 {
                if desc.cache.is_some()
                    && objc2::available!(macos = 11.0, ios = 14.0, tvos = 14.0, visionos = 1.0)
                {
                    d.setBinaryArchives(None);
                }
                let functions = if all_builtin
                    && let Some(vs_key) = stage_builtin_key(&vertex, &layout, 0, points)
                    && let Some(fs_key) = match &fragment_stage {
                        Some(stage) => stage_builtin_key(stage, &layout, 1, points).map(Some),
                        None => Some(None),
                    }
                {
                    d.setVertexFunction(None);
                    d.setFragmentFunction(None);
                    XrFunctions::Builtin { vs: vs_key, fs: fs_key }
                } else {
                    XrFunctions::Retained
                };
                let cache_weak = PipelineCache::of(desc.cache).and_then(PipelineCache::archive_weak);
                Some(Box::new(XrSpecializer::new(d, functions, cache_weak, rgba16f_mask)))
            } else {
                None
            };
            Ok((state, xr, depth_stencil, sized))
        })().map(|built| Some((built, layout)))
    });
    let ((state, xr, depth_stencil, sized), layout) = match built {
        Ok(Some(((state, xr, depth_stencil, sized), layout))) => ((Some(state), xr, depth_stencil, sized), layout),
        Ok(None) => ((None, None, None, [Vec::new(), Vec::new()]), PipelineLayout::empty()),
        Err(error) => {
            report_pipeline_error(shared, label, error);
            ((None, None, None, [Vec::new(), Vec::new()]), PipelineLayout::empty())
        }
    };
    let mut color_buf = [None; crate::bundle_check::MAX_COLOR_ATTACHMENTS];
    let color_len = desc.fragment.as_ref().map_or(0, |f| {
        let n = f.targets.len().min(color_buf.len());
        for (dst, src) in color_buf[..n].iter_mut().zip(&f.targets[..n]) {
            *dst = src.as_ref().map(|t| t.format);
        }
        n
    });
    let pass_context = crate::bundle_check::PassContext::new(
        &color_buf[..color_len],
        desc.depth_stencil.as_ref().map(|ds| ds.format),
        desc.multisample.count.max(1),
        desc.multiview_mask,
        false,
        false,
    );
    let writes_depth = desc
        .depth_stencil
        .as_ref()
        .is_some_and(|ds| ds.format.has_depth_aspect() && !ds.is_depth_read_only());
    let writes_stencil = desc.depth_stencil.as_ref().is_some_and(|ds| {
        ds.format.has_stencil_aspect() && !ds.is_stencil_read_only(desc.primitive.cull_mode)
    });
    let _live = state.is_some().then(|| Live::new(&shared.render_pipelines));
    let raw = PipelineRaw {
        state,
        xr,
        depth_stencil,
        layout,
        primitive,
        cull: match desc.primitive.cull_mode {
            None => MTLCullMode::None,
            Some(wgpu::Face::Front) => MTLCullMode::Front,
            Some(wgpu::Face::Back) => MTLCullMode::Back,
        },
        winding: match desc.primitive.front_face {
            wgpu::FrontFace::Cw => MTLWinding::Clockwise,
            wgpu::FrontFace::Ccw => MTLWinding::CounterClockwise,
        },
        fill: match desc.primitive.polygon_mode {
            wgpu::PolygonMode::Line => MTLTriangleFillMode::Lines,
            _ => MTLTriangleFillMode::Fill,
        },
        depth_clip: if desc.primitive.unclipped_depth {
            MTLDepthClipMode::Clamp
        } else {
            MTLDepthClipMode::Clip
        },
        pass_context,
        writes_depth,
        writes_stencil,
        sized,
        _live,
    };
    RenderPipeline { shared: shared.clone(), raw: Arc::new(raw) }
}

impl RenderPipelineInterface for RenderPipeline {
    fn get_bind_group_layout(&self, index: u32) -> DispatchBindGroupLayout {
        self.raw.layout.group(&self.shared, index)
    }
}
