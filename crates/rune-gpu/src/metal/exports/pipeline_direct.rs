//! Zero-vtable direct `BindGroup`, `RenderPipeline`, and `ComputePipeline` creation for
//! `metal::exports`.

#![allow(unsafe_code)]

use std::sync::Arc;

use objc2_metal::{
    MTLBlendFactor, MTLBlendOperation, MTLColorWriteMask, MTLCompareFunction,
    MTLComputePipelineDescriptor, MTLCullMode, MTLDepthClipMode, MTLDepthStencilDescriptor,
    MTLDevice, MTLPipelineOption, MTLPrimitiveTopologyClass, MTLPrimitiveType,
    MTLRenderPipelineDescriptor, MTLSize, MTLStencilDescriptor, MTLStencilOperation,
    MTLTriangleFillMode, MTLVertexDescriptor, MTLVertexStepFunction, MTLWinding,
};

use crate::types;

use super::super::compute::{ComputePipeline as RawComputePipeline, ComputeRaw};
use super::super::device::Shared;
use super::super::format::{try_pixel_format, try_vertex_format};
use super::super::layout::{
    BindGroup as RawBindGroup, BufferBind, COMPUTE, Counts, GroupRaw, LayoutRaw,
    PipelineLayout as RawPipelineLayout, STAGES, track_view, try_target,
};
use super::super::pipeline::{PipelineRaw, RenderPipeline as RawRenderPipeline, vertex_slot};
use super::super::resource::Live;
use super::super::shader::{BindSamplerTarget, Point, ShaderStage, compile_direct};
use super::command::{
    BindGroupDescriptor, BindingResource, ComputePipelineDescriptor, RenderPipelineDescriptor,
};
use super::convert::to_wgpu_texture_format;
use super::resources::{BindGroup, ComputePipeline, RenderPipeline};

pub(super) fn create_bind_group_direct(
    shared: &Arc<Shared>,
    desc: &BindGroupDescriptor<'_>,
) -> BindGroup {
    let label = desc.label.unwrap_or("bind group");
    let layout = &desc.layout.raw;
    let live = Live::new(&shared.bind_groups);
    let mut group = GroupRaw::new_for_device(shared.device_id(), live);
    if !layout.valid {
        group.invalid = true;
        return BindGroup { raw: Some(Arc::new(RawBindGroup { raw: Arc::new(group) })), buffers: Vec::new() };
    }
    let mut bound_buffers = Vec::new();
    let mut counts = [Counts::default(); 3];
    let mut dynamic = 0usize;
    for entry in layout.entries.iter() {
        let Some(given) = desc.entries.iter().find(|e| e.binding == entry.binding) else {
            shared.report(
                wgpu::ErrorFilter::Validation,
                format!("{label}: missing binding {}", entry.binding),
            );
            group.invalid = true;
            return BindGroup { raw: Some(Arc::new(RawBindGroup { raw: Arc::new(group) })), buffers: Vec::new() };
        };
        let dyn_idx = match entry.ty {
            wgpu::BindingType::Buffer { has_dynamic_offset: true, .. } => {
                dynamic += 1;
                Some(dynamic - 1)
            }
            _ => None,
        };
        if let BindingResource::Buffer(b) = &given.resource {
            bound_buffers.push(b.buffer.clone());
        }
        if let (
            wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { .. }, .. },
            BindingResource::Buffer(b),
        ) = (&entry.ty, &given.resource)
        {
            let size = b
                .size
                .map_or_else(|| b.buffer.size().saturating_sub(b.offset), |s| s.get());
            group
                .sizes
                .push((entry.binding, 0, u32::try_from(size).unwrap_or(u32::MAX)));
        }
        match &given.resource {
            BindingResource::TextureView(v) if v.raw.raw.raw.is_some() => {
                track_view(&mut group, &v.raw.raw);
            }
            BindingResource::ExternalTexture(ext) => {
                // P1-4: retain foreign owners (e.g. IOSurface / CVPixelBuffer), shared-texture
                // uses, and lazy-clear views for every plane through command buffer retirement!
                for plane in &ext.planes {
                    track_view(&mut group, &plane.raw.raw);
                }
            }
            _ => {}
        }
        for (s, stage) in STAGES.iter().enumerate() {
            if !entry.visibility.contains(*stage) {
                continue;
            }
            let slot = match try_target(entry, &mut counts[s]) {
                Ok(slot) => slot,
                Err(msg) => {
                    shared.report(wgpu::ErrorFilter::Validation, format!("{label}: {msg}"));
                    group.invalid = true;
                    return BindGroup { raw: Some(Arc::new(RawBindGroup { raw: Arc::new(group) })), buffers: Vec::new() };
                }
            };
            let binds = &mut group.stages[s];
            match &given.resource {
                BindingResource::Buffer(b) => {
                    let Some(at) = slot.buffer else {
                        group.invalid = true;
                        return BindGroup { raw: Some(Arc::new(RawBindGroup { raw: Arc::new(group) })), buffers: Vec::new() };
                    };
                    if !b.buffer.raw.store.is_valid() {
                        group.invalid = true;
                        return BindGroup { raw: Some(Arc::new(RawBindGroup { raw: Arc::new(group) })), buffers: Vec::new() };
                    }
                    binds.buffers.push(BufferBind {
                        slot: at,
                        store: b.buffer.raw.store.clone(),
                        offset: b.offset,
                        dynamic: dyn_idx,
                    });
                }
                BindingResource::TextureView(v) => {
                    if let Some(ext_slot) = slot.external_texture {
                        // Direct TextureView bound to ExternalTexture layout entry: bind 3 planes
                        // + default identity 208-byte ExternalTextureParams buffer (P1-4).
                        let (Some(raw_tex), Some(params_store)) =
                            (v.raw.raw.raw.clone(), shared.default_external_texture_params())
                        else {
                            group.invalid = true;
                            return BindGroup { raw: Some(Arc::new(RawBindGroup { raw: Arc::new(group) })), buffers: Vec::new() };
                        };
                        binds.textures.push((ext_slot.planes[0], raw_tex.clone()));
                        binds.textures.push((ext_slot.planes[1], raw_tex.clone()));
                        binds.textures.push((ext_slot.planes[2], raw_tex));
                        binds.buffers.push(BufferBind {
                            slot: ext_slot.params,
                            store: params_store,
                            offset: 0,
                            dynamic: None,
                        });
                    } else {
                        let Some(at) = slot.texture else {
                            group.invalid = true;
                            return BindGroup { raw: Some(Arc::new(RawBindGroup { raw: Arc::new(group) })), buffers: Vec::new() };
                        };
                        let Some(raw_tex) = v.raw.raw.raw.clone() else {
                            group.invalid = true;
                            return BindGroup { raw: Some(Arc::new(RawBindGroup { raw: Arc::new(group) })), buffers: Vec::new() };
                        };
                        binds.textures.push((at, raw_tex));
                    }
                }
                BindingResource::Sampler(smp) => {
                    let Some(BindSamplerTarget::Resource(at)) = slot.sampler else {
                        group.invalid = true;
                        return BindGroup { raw: Some(Arc::new(RawBindGroup { raw: Arc::new(group) })), buffers: Vec::new() };
                    };
                    let Some(raw_smp) = smp.raw.raw.raw.clone() else {
                        group.invalid = true;
                        return BindGroup { raw: Some(Arc::new(RawBindGroup { raw: Arc::new(group) })), buffers: Vec::new() };
                    };
                    binds.samplers.push((at, raw_smp));
                }
                BindingResource::ExternalTexture(ext) => {
                    let (Some(ext_slot), Some(p0), Some(params_store)) =
                        (slot.external_texture, ext.planes.first(), ext.params_store.clone())
                    else {
                        group.invalid = true;
                        return BindGroup { raw: Some(Arc::new(RawBindGroup { raw: Arc::new(group) })), buffers: Vec::new() };
                    };
                    let Some(raw0) = p0.raw.raw.raw.clone() else {
                        group.invalid = true;
                        return BindGroup { raw: Some(Arc::new(RawBindGroup { raw: Arc::new(group) })), buffers: Vec::new() };
                    };
                    let raw1 = ext.planes.get(1).and_then(|v| v.raw.raw.raw.clone()).unwrap_or_else(|| raw0.clone());
                    let raw2 = ext.planes.get(2).and_then(|v| v.raw.raw.raw.clone()).unwrap_or_else(|| raw0.clone());
                    binds.textures.push((ext_slot.planes[0], raw0));
                    binds.textures.push((ext_slot.planes[1], raw1));
                    binds.textures.push((ext_slot.planes[2], raw2));
                    // P1-4: bind the 208-byte ExternalTextureParams constant buffer!
                    binds.buffers.push(BufferBind {
                        slot: ext_slot.params,
                        store: params_store,
                        offset: 0,
                        dynamic: None,
                    });
                }
                _ => {
                    shared.report(
                        wgpu::ErrorFilter::Validation,
                        format!("{label}: binding {} array resource requires direct binding array", entry.binding),
                    );
                    group.invalid = true;
                    return BindGroup { raw: Some(Arc::new(RawBindGroup { raw: Arc::new(group) })), buffers: Vec::new() };
                }
            }
        }
    }
    group.dynamic_count = dynamic;
    BindGroup { raw: Some(Arc::new(RawBindGroup { raw: Arc::new(group) })), buffers: bound_buffers }
}

pub(super) fn create_compute_pipeline_direct(
    shared: &Arc<Shared>,
    desc: &ComputePipelineDescriptor<'_>,
) -> ComputePipeline {
    let label = desc.label.unwrap_or("compute pipeline");
    let layout: Arc<LayoutRaw> = match desc.layout.and_then(|l| l.raw.as_ref()) {
        Some(pl) if !pl.raw.invalid => Arc::clone(&pl.raw),
        Some(_) => {
            return ComputePipeline {
                layouts: Vec::new(),
                raw: Some(Arc::new(RawComputePipeline {
                    shared: Arc::clone(shared),
                    raw: Arc::new(ComputeRaw {
                        state: None,
                        layout: RawPipelineLayout::empty(),
                        sized: Vec::new(),
                        workgroup_memory: Box::default(),
                        workgroup: MTLSize { width: 1, height: 1, depth: 1 },
                    }),
                })),
            };
        }
        None => RawPipelineLayout::empty(),
    };
    let point = Point {
        kind: ShaderStage::Compute,
        entry: desc.entry_point,
        constants: desc.compilation_options.constants,
    };
    match compile_direct(shared, &desc.module.raw, point, &layout, COMPUTE, false) {
        Ok(cs) => {
            let d = MTLComputePipelineDescriptor::new();
            d.setComputeFunction(Some(&cs.function));
            match shared.device.newComputePipelineStateWithDescriptor_options_reflection_error(
                &d,
                MTLPipelineOption::empty(),
                None,
            ) {
                Ok(state) => {
                    let [x, y, z] = cs.workgroup.map(|n| n as usize);
                    let workgroup_memory = cs
                        .workgroup_memory
                        .into_iter()
                        .map(|sz| sz.next_multiple_of(16))
                        .collect();
                    ComputePipeline {
                        layouts: Vec::new(),
                        raw: Some(Arc::new(RawComputePipeline {
                            shared: Arc::clone(shared),
                            raw: Arc::new(ComputeRaw {
                                state: Some(state),
                                layout,
                                sized: cs.sized,
                                workgroup_memory,
                                workgroup: MTLSize { width: x, height: y, depth: z },
                            }),
                        })),
                    }
                }
                Err(err) => {
                    shared.report(wgpu::ErrorFilter::Internal, format!("{label}: {err}"));
                    ComputePipeline { raw: None, layouts: Vec::new() }
                }
            }
        }
        Err(err) => {
            super::super::pipeline::report_pipeline_error(shared, label, err);
            ComputePipeline { raw: None, layouts: Vec::new() }
        }
    }
}

fn map_blend_factor(f: types::BlendFactor) -> MTLBlendFactor {
    match f {
        types::BlendFactor::Zero => MTLBlendFactor::Zero,
        types::BlendFactor::One => MTLBlendFactor::One,
        types::BlendFactor::Src => MTLBlendFactor::SourceColor,
        types::BlendFactor::OneMinusSrc => MTLBlendFactor::OneMinusSourceColor,
        types::BlendFactor::SrcAlpha => MTLBlendFactor::SourceAlpha,
        types::BlendFactor::OneMinusSrcAlpha => MTLBlendFactor::OneMinusSourceAlpha,
        types::BlendFactor::Dst => MTLBlendFactor::DestinationColor,
        types::BlendFactor::OneMinusDst => MTLBlendFactor::OneMinusDestinationColor,
        types::BlendFactor::DstAlpha => MTLBlendFactor::DestinationAlpha,
        types::BlendFactor::OneMinusDstAlpha => MTLBlendFactor::OneMinusDestinationAlpha,
        types::BlendFactor::SrcAlphaSaturated => MTLBlendFactor::SourceAlphaSaturated,
        types::BlendFactor::Constant => MTLBlendFactor::BlendColor,
        types::BlendFactor::OneMinusConstant => MTLBlendFactor::OneMinusBlendColor,
        types::BlendFactor::Src1 => MTLBlendFactor::Source1Color,
        types::BlendFactor::OneMinusSrc1 => MTLBlendFactor::OneMinusSource1Color,
        types::BlendFactor::Src1Alpha => MTLBlendFactor::Source1Alpha,
        types::BlendFactor::OneMinusSrc1Alpha => MTLBlendFactor::OneMinusSource1Alpha,
    }
}

fn map_blend_op(op: types::BlendOperation) -> MTLBlendOperation {
    match op {
        types::BlendOperation::Add => MTLBlendOperation::Add,
        types::BlendOperation::Subtract => MTLBlendOperation::Subtract,
        types::BlendOperation::ReverseSubtract => MTLBlendOperation::ReverseSubtract,
        types::BlendOperation::Min => MTLBlendOperation::Min,
        types::BlendOperation::Max => MTLBlendOperation::Max,
    }
}

pub(super) fn create_render_pipeline_direct(
    shared: &Arc<Shared>,
    desc: &RenderPipelineDescriptor<'_>,
) -> RenderPipeline {
    let label = desc.label.unwrap_or("render pipeline");
    let layout: Arc<LayoutRaw> = match desc.layout.and_then(|l| l.raw.as_ref()) {
        Some(pl) if !pl.raw.invalid => Arc::clone(&pl.raw),
        Some(_) => return RenderPipeline::new(None, Vec::new()),
        None => RawPipelineLayout::empty(),
    };
    let (class, primitive) = match desc.primitive.topology {
        types::PrimitiveTopology::PointList => (MTLPrimitiveTopologyClass::Point, MTLPrimitiveType::Point),
        types::PrimitiveTopology::LineList => (MTLPrimitiveTopologyClass::Line, MTLPrimitiveType::Line),
        types::PrimitiveTopology::LineStrip => (MTLPrimitiveTopologyClass::Line, MTLPrimitiveType::LineStrip),
        types::PrimitiveTopology::TriangleList => (MTLPrimitiveTopologyClass::Triangle, MTLPrimitiveType::Triangle),
        types::PrimitiveTopology::TriangleStrip => (MTLPrimitiveTopologyClass::Triangle, MTLPrimitiveType::TriangleStrip),
    };
    let points = class == MTLPrimitiveTopologyClass::Point;
    let vs = match compile_direct(
        shared,
        &desc.vertex.module.raw,
        Point {
            kind: ShaderStage::Vertex,
            entry: desc.vertex.entry_point,
            constants: desc.vertex.compilation_options.constants,
        },
        &layout,
        0,
        points,
    ) {
        Ok(c) => c,
        Err(err) => {
            super::super::pipeline::report_pipeline_error(shared, label, err);
            return RenderPipeline::new(None, Vec::new());
        }
    };
    let d = MTLRenderPipelineDescriptor::new();
    d.setVertexFunction(Some(&vs.function));
    let mut sized = [vs.sized, Vec::new()];
    let mut color_buf = [None; crate::bundle_check::MAX_COLOR_ATTACHMENTS];
    let mut color_len = 0usize;
    if let Some(frag) = &desc.fragment {
        match compile_direct(
            shared,
            &frag.module.raw,
            Point {
                kind: ShaderStage::Fragment,
                entry: frag.entry_point,
                constants: frag.compilation_options.constants,
            },
            &layout,
            1,
            points,
        ) {
            Ok(fs) => {
                d.setFragmentFunction(Some(&fs.function));
                sized[1] = fs.sized;
            }
            Err(err) => {
                super::super::pipeline::report_pipeline_error(shared, label, err);
                return RenderPipeline::new(None, Vec::new());
            }
        }
        color_len = frag.targets.len().min(crate::bundle_check::MAX_COLOR_ATTACHMENTS);
        for (i, slot) in frag.targets.iter().enumerate() {
            let Some(target) = slot else { continue };
            let wf = to_wgpu_texture_format(target.format);
            if i < color_buf.len() {
                color_buf[i] = Some(wf);
            }
            let Some(mtl_fmt) = try_pixel_format(wf) else {
                shared.report(wgpu::ErrorFilter::Validation, format!("{label}: unsupported target format {:?}", target.format));
                return RenderPipeline::new(None, Vec::new());
            };
            // SAFETY: `i < frag.targets.len() <= 8`.
            let att = unsafe { d.colorAttachments().objectAtIndexedSubscript(i) };
            att.setPixelFormat(mtl_fmt);
            let mut mask = MTLColorWriteMask::None;
            mask.set(MTLColorWriteMask::Red, target.write_mask.contains(types::ColorWrites::RED));
            mask.set(MTLColorWriteMask::Green, target.write_mask.contains(types::ColorWrites::GREEN));
            mask.set(MTLColorWriteMask::Blue, target.write_mask.contains(types::ColorWrites::BLUE));
            mask.set(MTLColorWriteMask::Alpha, target.write_mask.contains(types::ColorWrites::ALPHA));
            att.setWriteMask(mask);
            if let Some(blend) = target.blend {
                att.setBlendingEnabled(true);
                att.setRgbBlendOperation(map_blend_op(blend.color.operation));
                att.setSourceRGBBlendFactor(map_blend_factor(blend.color.src_factor));
                att.setDestinationRGBBlendFactor(map_blend_factor(blend.color.dst_factor));
                att.setAlphaBlendOperation(map_blend_op(blend.alpha.operation));
                att.setSourceAlphaBlendFactor(map_blend_factor(blend.alpha.src_factor));
                att.setDestinationAlphaBlendFactor(map_blend_factor(blend.alpha.dst_factor));
            }
        }
    }
    if !desc.vertex.buffers.is_empty() {
        let vd = MTLVertexDescriptor::new();
        for (i, slot) in desc.vertex.buffers.iter().enumerate() {
            let Some(vb) = slot.as_ref() else { continue; };
            let slot = vertex_slot(i as u32);
            // SAFETY: valid Metal vertex slot and attribute indices.
            unsafe {
                let vl = vd.layouts().objectAtIndexedSubscript(slot);
                vl.setStride(vb.array_stride as usize);
                vl.setStepFunction(match vb.step_mode {
                    types::VertexStepMode::Vertex => MTLVertexStepFunction::PerVertex,
                    types::VertexStepMode::Instance => MTLVertexStepFunction::PerInstance,
                });
                for a in vb.attributes {
                    let Some(fmt) = to_wgpu_vertex_format(a.format).and_then(try_vertex_format) else {
                        shared.report(
                            wgpu::ErrorFilter::Validation,
                            format!("{label}: unsupported vertex attribute format {:?}", a.format),
                        );
                        return RenderPipeline::new(None, Vec::new());
                    };
                    let attr = vd.attributes().objectAtIndexedSubscript(a.shader_location as usize);
                    attr.setFormat(fmt);
                    attr.setBufferIndex(slot);
                    attr.setOffset(a.offset as usize);
                }
            }
        }
        d.setVertexDescriptor(Some(&vd));
    }
    let mut depth_stencil_state = None;
    let mut writes_depth = false;
    let mut writes_stencil = false;
    if let Some(ds) = &desc.depth_stencil {
        let wgpu_ds_fmt = to_wgpu_texture_format(ds.format);
        let Some(mtl_ds_fmt) = try_pixel_format(wgpu_ds_fmt) else {
            shared.report(
                wgpu::ErrorFilter::Validation,
                format!("{label}: unsupported depth/stencil format {:?}", ds.format),
            );
            return RenderPipeline::new(None, Vec::new());
        };
        if ds.format.has_depth_aspect() {
            d.setDepthAttachmentPixelFormat(mtl_ds_fmt);
        }
        if ds.format.has_stencil_aspect() {
            d.setStencilAttachmentPixelFormat(mtl_ds_fmt);
        }
        let ds_desc = MTLDepthStencilDescriptor::new();
        ds_desc.setDepthCompareFunction(map_compare(
            ds.depth_compare.unwrap_or(types::CompareFunction::Always),
        ));
        let depth_write = ds.depth_write_enabled.unwrap_or(false);
        ds_desc.setDepthWriteEnabled(depth_write);
        writes_depth = depth_write;
        if ds.stencil.is_enabled() {
            let front = build_stencil_desc(&ds.stencil.front, ds.stencil.read_mask, ds.stencil.write_mask);
            let back = build_stencil_desc(&ds.stencil.back, ds.stencil.read_mask, ds.stencil.write_mask);
            ds_desc.setFrontFaceStencil(Some(&front));
            ds_desc.setBackFaceStencil(Some(&back));
            writes_stencil = ds.stencil.write_mask != 0;
        }
        let Some(mtl_ds) = shared.device.newDepthStencilStateWithDescriptor(&ds_desc) else {
            shared.report(
                wgpu::ErrorFilter::OutOfMemory,
                format!("{label}: Metal could not create depth stencil state"),
            );
            return RenderPipeline::new(None, Vec::new());
        };
        let bias = wgpu::DepthBiasState {
            constant: ds.bias.constant,
            slope_scale: ds.bias.slope_scale,
            clamp: ds.bias.clamp,
        };
        depth_stencil_state = Some((mtl_ds, bias));
    }
    // SAFETY: `class` matches `primitive`.
    unsafe { d.setInputPrimitiveTopology(class) };
    d.setRasterSampleCount(desc.multisample.count.max(1) as usize);
    d.setAlphaToCoverageEnabled(desc.multisample.alpha_to_coverage_enabled);
    let state = match shared.device.newRenderPipelineStateWithDescriptor_options_reflection_error(
        &d,
        MTLPipelineOption::empty(),
        None,
    ) {
        Ok(s) => s,
        Err(err) => {
            shared.report(wgpu::ErrorFilter::Internal, format!("{label}: {err}"));
            return RenderPipeline::new(None, Vec::new());
        }
    };
    let cull = match desc.primitive.cull_mode {
        None => MTLCullMode::None,
        Some(types::Face::Front) => MTLCullMode::Front,
        Some(types::Face::Back) => MTLCullMode::Back,
    };
    let winding = match desc.primitive.front_face {
        types::FrontFace::Ccw => MTLWinding::CounterClockwise,
        types::FrontFace::Cw => MTLWinding::Clockwise,
    };
    let fill = match desc.primitive.polygon_mode {
        types::PolygonMode::Fill => MTLTriangleFillMode::Fill,
        types::PolygonMode::Line | types::PolygonMode::Point => MTLTriangleFillMode::Lines,
    };
    let depth_clip = if desc.primitive.unclipped_depth {
        MTLDepthClipMode::Clamp
    } else {
        MTLDepthClipMode::Clip
    };
    let pass_context = crate::bundle_check::PassContext::new(
        &color_buf[..color_len],
        desc.depth_stencil.as_ref().map(|ds| to_wgpu_texture_format(ds.format)),
        desc.multisample.count.max(1),
        desc.multiview_mask,
        !writes_depth,
        !writes_stencil,
    );
    RenderPipeline::new(Some(Arc::new(RawRenderPipeline {
            shared: Arc::clone(shared),
            raw: Arc::new(PipelineRaw {
                state: Some(state),
                xr: None,
                depth_stencil: depth_stencil_state,
                layout,
                primitive,
                cull,
                winding,
                fill,
                depth_clip,
                pass_context,
                writes_depth,
                writes_stencil,
                sized,
                _live: Some(Live::new(&shared.render_pipelines)),
            }),
        })), Vec::new())
}

fn to_wgpu_vertex_format(f: types::VertexFormat) -> Option<wgpu::VertexFormat> {
    use types::VertexFormat as V;
    use wgpu::VertexFormat as W;
    Some(match f {
        V::Uint8 => W::Uint8,
        V::Uint8x2 => W::Uint8x2,
        V::Uint8x4 => W::Uint8x4,
        V::Sint8 => W::Sint8,
        V::Sint8x2 => W::Sint8x2,
        V::Sint8x4 => W::Sint8x4,
        V::Unorm8 => W::Unorm8,
        V::Unorm8x2 => W::Unorm8x2,
        V::Unorm8x4 => W::Unorm8x4,
        V::Snorm8 => W::Snorm8,
        V::Snorm8x2 => W::Snorm8x2,
        V::Snorm8x4 => W::Snorm8x4,
        V::Uint16 => W::Uint16,
        V::Uint16x2 => W::Uint16x2,
        V::Uint16x4 => W::Uint16x4,
        V::Sint16 => W::Sint16,
        V::Sint16x2 => W::Sint16x2,
        V::Sint16x4 => W::Sint16x4,
        V::Unorm16 => W::Unorm16,
        V::Unorm16x2 => W::Unorm16x2,
        V::Unorm16x4 => W::Unorm16x4,
        V::Snorm16 => W::Snorm16,
        V::Snorm16x2 => W::Snorm16x2,
        V::Snorm16x4 => W::Snorm16x4,
        V::Float16 => W::Float16,
        V::Float16x2 => W::Float16x2,
        V::Float16x4 => W::Float16x4,
        V::Float32 => W::Float32,
        V::Float32x2 => W::Float32x2,
        V::Float32x3 => W::Float32x3,
        V::Float32x4 => W::Float32x4,
        V::Uint32 => W::Uint32,
        V::Uint32x2 => W::Uint32x2,
        V::Uint32x3 => W::Uint32x3,
        V::Uint32x4 => W::Uint32x4,
        V::Sint32 => W::Sint32,
        V::Sint32x2 => W::Sint32x2,
        V::Sint32x3 => W::Sint32x3,
        V::Sint32x4 => W::Sint32x4,
        V::Unorm10_10_10_2 => W::Unorm10_10_10_2,
        V::Unorm8x4Bgra => W::Unorm8x4Bgra,
        V::Float64 | V::Float64x2 | V::Float64x3 | V::Float64x4 => return None,
    })
}

fn map_compare(c: types::CompareFunction) -> MTLCompareFunction {
    match c {
        types::CompareFunction::Never => MTLCompareFunction::Never,
        types::CompareFunction::Less => MTLCompareFunction::Less,
        types::CompareFunction::Equal => MTLCompareFunction::Equal,
        types::CompareFunction::LessEqual => MTLCompareFunction::LessEqual,
        types::CompareFunction::Greater => MTLCompareFunction::Greater,
        types::CompareFunction::NotEqual => MTLCompareFunction::NotEqual,
        types::CompareFunction::GreaterEqual => MTLCompareFunction::GreaterEqual,
        types::CompareFunction::Always => MTLCompareFunction::Always,
    }
}

fn map_stencil_op(op: types::StencilOperation) -> MTLStencilOperation {
    match op {
        types::StencilOperation::Keep => MTLStencilOperation::Keep,
        types::StencilOperation::Zero => MTLStencilOperation::Zero,
        types::StencilOperation::Replace => MTLStencilOperation::Replace,
        types::StencilOperation::Invert => MTLStencilOperation::Invert,
        types::StencilOperation::IncrementClamp => MTLStencilOperation::IncrementClamp,
        types::StencilOperation::DecrementClamp => MTLStencilOperation::DecrementClamp,
        types::StencilOperation::IncrementWrap => MTLStencilOperation::IncrementWrap,
        types::StencilOperation::DecrementWrap => MTLStencilOperation::DecrementWrap,
    }
}

fn build_stencil_desc(
    face: &types::StencilFaceState,
    read_mask: u32,
    write_mask: u32,
) -> objc2::rc::Retained<MTLStencilDescriptor> {
    let d = MTLStencilDescriptor::new();
    d.setStencilCompareFunction(map_compare(face.compare));
    d.setReadMask(read_mask);
    d.setWriteMask(write_mask);
    d.setStencilFailureOperation(map_stencil_op(face.fail_op));
    d.setDepthFailureOperation(map_stencil_op(face.depth_fail_op));
    d.setDepthStencilPassOperation(map_stencil_op(face.pass_op));
    d
}