//! Render pipelines: each stage compiled against the layout, vertex buffers described at the
//! top buffer slots (vertex buffer `i` at 30 - i), and the color targets' formats and blending.

#![allow(unsafe_code)]

use std::sync::Arc;

#[cfg(debug_assertions)]
use objc2_foundation::NSString;
use objc2::rc::Retained;
use objc2_metal::{
    MTLBinaryArchive, MTLBlendFactor, MTLBlendOperation, MTLColorWriteMask, MTLCullMode, MTLDepthClipMode, MTLDepthStencilDescriptor,
    MTLDepthStencilState, MTLDevice, MTLPipelineOption, MTLPixelFormat, MTLPrimitiveTopologyClass, MTLPrimitiveType, MTLRenderPipelineDescriptor,
    MTLRenderPipelineState, MTLStencilDescriptor, MTLStencilOperation, MTLTriangleFillMode, MTLVertexDescriptor,
    MTLVertexStepFunction, MTLWinding,
};
use wgpu::custom::*;
use wgpu::naga;

use super::cache::PipelineCache;
use super::derive::{self, Use};
use super::format::{try_pixel_format, try_vertex_format};
use super::layout::{LayoutRaw, PipelineLayout};
use super::resource::{Live, compare};
use super::shader::{CompileError, Stage, compile};
use super::{Obj, Shared, send_sync};

/// Metal's buffer slots per stage; vertex buffers count down from the last.
const MAX_BUFFERS: usize = 31;

#[derive(Debug)]
pub(crate) struct RenderPipeline {
    pub(super) shared: Arc<Shared>,
    pub(super) raw: Arc<PipelineRaw>,
}

#[derive(Debug)]
pub(crate) struct PipelineRaw {
    /// `None` when pipeline creation failed inside an active wgpu error scope.
    pub(super) state: Option<Obj<dyn MTLRenderPipelineState>>,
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
    pub(super) sized: [Vec<(naga::ResourceBinding, u32)>; 2],
    _live: Option<Live>,
}
send_sync!(PipelineRaw);

pub(super) fn vertex_slot(index: u32) -> usize { MAX_BUFFERS - 1 - index as usize }

struct PipelineError {
    validation: bool,
    message: String,
}

impl PipelineError {
    fn validation(message: String) -> Self { Self { validation: true, message } }
    fn internal(message: String) -> Self { Self { validation: false, message } }
    fn from_compile(err: CompileError) -> Self {
        match err {
            CompileError::Validation(msg) => Self::validation(msg),
            CompileError::Internal(msg) => Self::internal(msg),
        }
    }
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
    // A layout derived from the shaders can fail like the pipeline: both go to the error scope.
    let layout = match desc.layout {
        Some(layout) => match layout.as_custom::<PipelineLayout>() {
            Some(pl) if pl.raw.invalid => {
                return RenderPipeline {
                    shared: shared.clone(),
                    raw: Arc::new(PipelineRaw {
                        state: None,
                        depth_stencil: None,
                        layout: PipelineLayout::empty(),
                        primitive: topology(desc.primitive.topology).1,
                        cull: MTLCullMode::None,
                        winding: MTLWinding::CounterClockwise,
                        fill: MTLTriangleFillMode::Fill,
                        depth_clip: MTLDepthClipMode::Clip,
                        pass_context: crate::bundle_check::PassContext::default(),
                        writes_depth: false,
                        writes_stencil: false,
                        sized: [Vec::new(), Vec::new()],
                        _live: None,
                    }),
                };
            }
            Some(pl) => Ok(pl.raw.clone()),
            None => Err("pipeline layout does not belong to Rune's Metal backend".into()),
        },
        None => {
            let vertex = Use { module: desc.vertex.module, entry: desc.vertex.entry_point, kind: naga::ShaderStage::Vertex };
            let fragment = desc.fragment.as_ref().map(|f| Use { module: f.module, entry: f.entry_point, kind: naga::ShaderStage::Fragment });
            derive::layout(&[Some(vertex), fragment].into_iter().flatten().collect::<Vec<_>>(), shared.device_features, shared.binding_array_limits, shared.ray_query_limits)
        }
    };
    let (class, primitive) = topology(desc.primitive.topology);
    let points = class == MTLPrimitiveTopologyClass::Point;
    let d = MTLRenderPipelineDescriptor::new();
    #[cfg(debug_assertions)]
    if let Some(label) = desc.label { d.setLabel(Some(&NSString::from_str(label))); }
    let max_targets = shared.max_color_attachments;
    type Built = (Obj<dyn MTLRenderPipelineState>, Option<(Obj<dyn MTLDepthStencilState>, wgpu::DepthBiasState)>, [Vec<(naga::ResourceBinding, u32)>; 2]);
    let built = layout.map_err(PipelineError::validation).and_then(|layout| (|| -> Result<Built, PipelineError> {
        let vertex = Stage { module: desc.vertex.module, entry: desc.vertex.entry_point, constants: desc.vertex.compilation_options.constants,
            kind: naga::ShaderStage::Vertex };
        let vs = compile(shared, &vertex, &layout, 0, points).map_err(PipelineError::from_compile)?;
        let mut used_builtin = vs.from_builtin;
        d.setVertexFunction(Some(&vs.function));
        let mut sized = [vs.sized, Vec::new()];
        if let Some(fragment) = &desc.fragment {
            let stage = Stage { module: fragment.module, entry: fragment.entry_point, constants: fragment.compilation_options.constants,
                kind: naga::ShaderStage::Fragment };
            let fs = compile(shared, &stage, &layout, 1, points).map_err(PipelineError::from_compile)?;
            used_builtin |= fs.from_builtin;
            d.setFragmentFunction(Some(&fs.function));
            sized[1] = fs.sized;
            if fragment.targets.len() > max_targets {
                return Err(PipelineError::validation(super::unsupported_message(format_args!("more than {max_targets} color targets"))));
            }
            for (i, target) in fragment.targets.iter().enumerate() {
                // SAFETY: `i < fragment.targets.len() <= max_targets <= 8`, within Metal's color attachment array.
                let attachment = unsafe { d.colorAttachments().objectAtIndexedSubscript(i) };
                let Some(target) = target else { attachment.setPixelFormat(MTLPixelFormat::Invalid); continue };
                if target.format.is_compressed() {
                    return Err(PipelineError::validation(format!("compressed texture format {:?} cannot be used as a color attachment", target.format)));
                }
                let fmt = try_pixel_format(target.format)
                    .ok_or_else(|| PipelineError::validation(super::unsupported_message(format_args!("texture format {:?}", target.format))))?;
                attachment.setPixelFormat(fmt);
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
                if ds.format.is_compressed() {
                    return Err(PipelineError::validation(format!("compressed texture format {:?} cannot be used as a depth-stencil attachment", ds.format)));
                }
                let fmt = try_pixel_format(ds.format)
                    .ok_or_else(|| PipelineError::validation(super::unsupported_message(format_args!("texture format {:?}", ds.format))))?;
                if ds.format.has_depth_aspect() {
                    d.setDepthAttachmentPixelFormat(fmt);
                }
                if ds.format.has_stencil_aspect() {
                    d.setStencilAttachmentPixelFormat(fmt);
                }
                let ds_desc = depth_stencil_descriptor(ds);
                let ds_state = shared.device.newDepthStencilStateWithDescriptor(&ds_desc)
                    .ok_or_else(|| PipelineError::internal("Metal refused depth stencil state".to_owned()))?;
                Some((ds_state, ds.bias))
            }
            None => None,
        };
        let vdesc = vertex_descriptor(desc.vertex.buffers).map_err(PipelineError::validation)?;
        d.setVertexDescriptor(vdesc.as_deref());
        // SAFETY: the class matches the primitive type every draw with this pipeline uses.
        unsafe { d.setInputPrimitiveTopology(class) };
        d.setRasterSampleCount(desc.multisample.count.max(1) as usize);
        d.setAlphaToCoverageEnabled(desc.multisample.alpha_to_coverage_enabled);
        let make_state = || {
            let make = |options| shared.device.newRenderPipelineStateWithDescriptor_options_reflection_error(&d, options, None);
            match PipelineCache::of(desc.cache) {
                Some(cache) => cache.make(|archives| d.setBinaryArchives(Some(archives)), |archive| archive.addRenderPipelineFunctionsWithDescriptor_error(&d).is_ok(), make),
                None => make(MTLPipelineOption::empty()),
            }.map_err(|e| e.localizedDescription().to_string())
        };
        let state = match make_state() {
            Ok(state) => state,
            Err(err) if used_builtin => {
                shared.disable_builtin();
                let vs = compile(shared, &vertex, &layout, 0, points).map_err(PipelineError::from_compile)?;
                d.setVertexFunction(Some(&vs.function));
                sized[0] = vs.sized;
                if let Some(fragment) = &desc.fragment {
                    let stage = Stage { module: fragment.module, entry: fragment.entry_point, constants: fragment.compilation_options.constants,
                        kind: naga::ShaderStage::Fragment };
                    let fs = compile(shared, &stage, &layout, 1, points).map_err(PipelineError::from_compile)?;
                    d.setFragmentFunction(Some(&fs.function));
                    sized[1] = fs.sized;
                }
                make_state().map_err(|retry_err| PipelineError::internal(format!("{retry_err} (after builtin metallib failed: {err})")))?
            }
            Err(err) => return Err(PipelineError::internal(err)),
        };
        Ok((state, depth_stencil, sized))
    })().map(|built| (built, layout)));
    let ((state, depth_stencil, sized), layout) = match built {
        Ok(((state, depth_stencil, sized), layout)) => ((Some(state), depth_stencil, sized), layout),
        Err(error) => {
            let msg = format!("{label}: {}", error.message);
            if error.validation || !shared.capture_error(wgpu::ErrorFilter::Internal, msg.clone()) {
                shared.report(wgpu::ErrorFilter::Validation, msg);
            }
            ((None, None, [Vec::new(), Vec::new()]), PipelineLayout::empty())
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
