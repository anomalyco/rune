//! Zero-vtable direct `BindGroup`, `RenderPipeline`, and `ComputePipeline` creation for
//! `metal::exports`.

#![allow(unsafe_code)]

use std::sync::Arc;

use rune_objc::Retained;
use rune_objc::metal::{
    MTLBlendFactor, MTLBlendOperation, MTLColorWriteMask, MTLCompareFunction,
    MTLComputePipelineDescriptor, MTLCullMode, MTLDepthClipMode, MTLDepthStencilDescriptor,
    MTLPipelineOption, MTLPrimitiveTopologyClass, MTLPrimitiveType, MTLRenderPipelineDescriptor,
    MTLSize, MTLStencilDescriptor, MTLStencilOperation, MTLTriangleFillMode, MTLVertexDescriptor,
    MTLVertexStepFunction, MTLWinding,
};

use crate::types;

use super::super::compute::{ComputePipeline as RawComputePipeline, ComputeRaw};
use super::super::device::Shared;
use super::super::format::{try_pixel_format, try_vertex_format};
use super::super::layout::{
    BufferBind, COMPUTE, Counts, GroupRaw, LayoutRaw, PipelineLayout as RawPipelineLayout,
    STAGES, track_view, try_target,
};
use super::super::pipeline::{PipelineRaw, RenderPipeline as RawRenderPipeline, vertex_slot};
use super::super::resource::Live;
use super::super::shader::{BindSamplerTarget, Point, ShaderStage, compile_direct};
use super::command::{
    BindGroupDescriptor, BindingResource, ComputePipelineDescriptor, RenderPipelineDescriptor,
};
use super::resources::{BindGroup, BindGroupLayout, ComputePipeline, RenderPipeline};

#[cold]
fn invalid_bind_group(mut group: GroupRaw) -> BindGroup {
    group.invalid = true;
    group.bound_buffers = Default::default();
    BindGroup { raw: Some(Arc::new(group)) }
}

pub(super) fn create_bind_group_direct(
    shared: &Arc<Shared>,
    desc: &BindGroupDescriptor<'_>,
) -> BindGroup {
    let label = desc.label.unwrap_or("bind group");
    let layout = &desc.layout.raw;
    let live = Live::new(&shared.bind_groups);
    let mut group = GroupRaw::new_for_device(shared.device_id(), live);
    if !layout.valid {
        return invalid_bind_group(group);
    }
    let mut counts = [Counts::default(); 3];
    let mut dynamic = 0usize;
    for entry in layout.entries.iter() {
        let Some(given) = desc.entries.iter().find(|e| e.binding == entry.binding) else {
            shared.report(
                crate::types::ErrorFilter::Validation,
                format!("{label}: missing binding {}", entry.binding),
            );
            return invalid_bind_group(group);
        };
        let mut bound_size = 0u64;
        let mut dyn_idx = None;
        if entry.count.is_none()
            && let crate::types::BindingType::Buffer { ty, has_dynamic_offset, min_binding_size } = &entry.ty
        {
            let BindingResource::Buffer(b) = &given.resource else {
                shared.report(
                    crate::types::ErrorFilter::Validation,
                    format!("{label}: binding {} expects a buffer resource", entry.binding),
                );
                return invalid_bind_group(group);
            };
            let is_storage = matches!(ty, crate::types::BufferBindingType::Storage { .. });
            bound_size = match crate::pass_check::validate_buffer_binding(
                label,
                entry.binding,
                is_storage,
                b.offset,
                b.size.map(core::num::NonZeroU64::get),
                b.buffer.size(),
                min_binding_size.map(core::num::NonZeroU64::get),
                shared.min_uniform_buffer_offset_alignment,
                shared.min_storage_buffer_offset_alignment,
            ) {
                Ok(size) => size,
                Err(msg) => {
                    shared.report(crate::types::ErrorFilter::Validation, msg);
                    return invalid_bind_group(group);
                }
            };
            if let Some(tracker) = &b.buffer.map_tracker {
                group.bound_buffers.push(Arc::clone(tracker));
            }
            if *has_dynamic_offset {
                group.dynamic_bindings.push(crate::pass_check::DynamicBufferBinding {
                    binding: entry.binding,
                    is_storage,
                    base_offset: b.offset,
                    bound_size,
                    buffer_size: b.buffer.size(),
                });
                dynamic += 1;
                dyn_idx = Some(dynamic - 1);
            }
            if is_storage {
                group
                    .sizes
                    .push((entry.binding, 0, u32::try_from(bound_size).unwrap_or(u32::MAX)));
            }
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
                    shared.report(crate::types::ErrorFilter::Validation, format!("{label}: {msg}"));
                    return invalid_bind_group(group);
                }
            };
            let binds = &mut group.stages[s];
            match &given.resource {
                BindingResource::Buffer(b) => {
                    let Some(at) = slot.buffer else {
                        return invalid_bind_group(group);
                    };
                    if !b.buffer.raw.store.is_valid() {
                        return invalid_bind_group(group);
                    }
                    binds.buffers.push(BufferBind {
                        slot: at,
                        store: b.buffer.raw.store.clone(),
                        offset: b.offset,
                        bound_size,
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
                            return invalid_bind_group(group);
                        };
                        binds.textures.push((ext_slot.planes[0], raw_tex.clone()));
                        binds.textures.push((ext_slot.planes[1], raw_tex.clone()));
                        binds.textures.push((ext_slot.planes[2], raw_tex));
                        binds.buffers.push(BufferBind {
                            slot: ext_slot.params,
                            store: params_store,
                            offset: 0,
                            bound_size: 0,
                            dynamic: None,
                        });
                    } else {
                        let Some(at) = slot.texture else {
                            return invalid_bind_group(group);
                        };
                        let Some(raw_tex) = v.raw.raw.raw.clone() else {
                            return invalid_bind_group(group);
                        };
                        binds.textures.push((at, raw_tex));
                    }
                }
                BindingResource::Sampler(smp) => {
                    let Some(BindSamplerTarget::Resource(at)) = slot.sampler else {
                        return invalid_bind_group(group);
                    };
                    let Some(raw_smp) = smp.raw.raw.raw.clone() else {
                        return invalid_bind_group(group);
                    };
                    binds.samplers.push((at, raw_smp));
                }
                BindingResource::ExternalTexture(ext) => {
                    let (Some(ext_slot), Some(p0), Some(params_store)) =
                        (slot.external_texture, ext.planes.first(), ext.params_store.clone())
                    else {
                        return invalid_bind_group(group);
                    };
                    let Some(raw0) = p0.raw.raw.raw.clone() else {
                        return invalid_bind_group(group);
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
                        bound_size: 0,
                        dynamic: None,
                    });
                }
                _ => {
                    shared.report(
                        crate::types::ErrorFilter::Validation,
                        format!("{label}: binding {} array resource requires direct binding array", entry.binding),
                    );
                    return invalid_bind_group(group);
                }
            }
        }
    }
    group.dynamic_count = dynamic;
    BindGroup { raw: Some(Arc::new(group)) }
}

pub(super) fn create_compute_pipeline_direct(
    shared: &Arc<Shared>,
    desc: &ComputePipelineDescriptor<'_>,
    layouts: Arc<[Option<BindGroupLayout>]>,
) -> ComputePipeline {
    let label = desc.label.unwrap_or("compute pipeline");
    let device_id = shared.device_id();
    let layout: Arc<LayoutRaw> = match desc.layout.and_then(|l| l.raw.as_ref()) {
        Some(pl) if !pl.raw.invalid => Arc::clone(&pl.raw),
        Some(_) => {
            return ComputePipeline {
                device_id,
                layouts,
                raw: Some(Arc::new(RawComputePipeline {
                    shared: Arc::clone(shared),
                    raw: Arc::new(ComputeRaw {
                        device_id,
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
            d.set_compute_function(Some(&cs.function));
            match shared.device.new_compute_pipeline_state(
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
                        device_id,
                        layouts,
                        raw: Some(Arc::new(RawComputePipeline {
                            shared: Arc::clone(shared),
                            raw: Arc::new(ComputeRaw {
                                device_id,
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
                    shared.report(crate::types::ErrorFilter::Internal, format!("{label}: {}", super::super::error_string(err)));
                    ComputePipeline { device_id, raw: None, layouts }
                }
            }
        }
        Err(err) => {
            super::super::pipeline::report_pipeline_error(shared, label, err);
            ComputePipeline { device_id, raw: None, layouts }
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

/// Whether `format` is a WebGPU color-renderable target format under `features`.
///
/// Metal natively accepts several non-renderable WebGPU formats (such as `Rgba8Snorm`) as render
/// target pixel formats, so validate against `TextureFormat::guaranteed_format_features` before
/// configuring `MTLRenderPipelineDescriptor`.
pub(super) fn is_color_renderable(format: types::TextureFormat, features: types::Features) -> bool {
    format.has_color_aspect()
        && !format.is_depth_stencil_format()
        && !format.is_compressed()
        && !format.is_multi_planar_format()
        && format
            .guaranteed_format_features(features)
            .allowed_usages
            .contains(types::TextureUsages::RENDER_ATTACHMENT)
}

pub(super) fn create_render_pipeline_direct(
    shared: &Arc<Shared>,
    desc: &RenderPipelineDescriptor<'_>,
    layouts: Arc<[Option<BindGroupLayout>]>,
) -> RenderPipeline {
    let label = desc.label.unwrap_or("render pipeline");
    let device_id = shared.device_id();
    let layout: Arc<LayoutRaw> = match desc.layout.and_then(|l| l.raw.as_ref()) {
        Some(pl) if !pl.raw.invalid => Arc::clone(&pl.raw),
        Some(_) => return RenderPipeline::new(device_id, None, layouts),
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
            return RenderPipeline::new(device_id, None, layouts);
        }
    };
    let d = MTLRenderPipelineDescriptor::new();
    d.set_vertex_function(Some(&vs.function));
    let mut sized = [vs.sized, Vec::new()];
    let mut color_buf = [None; super::super::pass::MAX_COLOR_ATTACHMENTS];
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
                d.set_fragment_function(Some(&fs.function));
                sized[1] = fs.sized;
            }
            Err(err) => {
                super::super::pipeline::report_pipeline_error(shared, label, err);
                return RenderPipeline::new(device_id, None, layouts);
            }
        }
        color_len = frag.targets.len().min(super::super::pass::MAX_COLOR_ATTACHMENTS);
        for (i, slot) in frag.targets.iter().enumerate() {
            let Some(target) = slot else { continue };
            let wf = target.format;
            if i < color_buf.len() {
                color_buf[i] = Some(wf);
            }
            if !is_color_renderable(wf, shared.device_features) {
                shared.report(
                    crate::types::ErrorFilter::Validation,
                    format!("{label}: color target {i} format {wf:?} is not color-renderable"),
                );
                return RenderPipeline::new(device_id, None, layouts);
            }
            let Some(mtl_fmt) = try_pixel_format(wf) else {
                shared.report(crate::types::ErrorFilter::Validation, format!("{label}: unsupported target format {:?}", target.format));
                return RenderPipeline::new(device_id, None, layouts);
            };
            // SAFETY: `i < frag.targets.len() <= 8`.
            let att = unsafe { d.color_attachments().object_at_indexed_subscript(i) };
            att.set_pixel_format(mtl_fmt);
            let mut mask = MTLColorWriteMask::None;
            if target.write_mask.contains(types::ColorWrites::RED) { mask |= MTLColorWriteMask::Red; }
            if target.write_mask.contains(types::ColorWrites::GREEN) { mask |= MTLColorWriteMask::Green; }
            if target.write_mask.contains(types::ColorWrites::BLUE) { mask |= MTLColorWriteMask::Blue; }
            if target.write_mask.contains(types::ColorWrites::ALPHA) { mask |= MTLColorWriteMask::Alpha; }
            att.set_write_mask(mask);
            if let Some(blend) = target.blend {
                att.set_blending_enabled(true);
                att.set_rgb_blend_operation(map_blend_op(blend.color.operation));
                att.set_source_rgb_blend_factor(map_blend_factor(blend.color.src_factor));
                att.set_destination_rgb_blend_factor(map_blend_factor(blend.color.dst_factor));
                att.set_alpha_blend_operation(map_blend_op(blend.alpha.operation));
                att.set_source_alpha_blend_factor(map_blend_factor(blend.alpha.src_factor));
                att.set_destination_alpha_blend_factor(map_blend_factor(blend.alpha.dst_factor));
            }
        }
    }
    let mut required_vertex_slots = 0u32;
    if !desc.vertex.buffers.is_empty() {
        let vd = MTLVertexDescriptor::new();
        for (i, slot) in desc.vertex.buffers.iter().enumerate() {
            let Some(vb) = slot.as_ref() else { continue; };
            if i < 32 {
                required_vertex_slots |= 1u32 << i;
            }
            let slot = vertex_slot(i as u32);
            // SAFETY: valid Metal vertex slot and attribute indices.
            unsafe {
                let vl = vd.layouts().object_at_indexed_subscript(slot);
                vl.set_stride(vb.array_stride as usize);
                vl.set_step_function(match vb.step_mode {
                    types::VertexStepMode::Vertex => MTLVertexStepFunction::PerVertex,
                    types::VertexStepMode::Instance => MTLVertexStepFunction::PerInstance,
                });
                for a in vb.attributes {
                    let Some(fmt) = Some(a.format).and_then(try_vertex_format) else {
                        shared.report(
                            crate::types::ErrorFilter::Validation,
                            format!("{label}: unsupported vertex attribute format {:?}", a.format),
                        );
                        return RenderPipeline::new(device_id, None, layouts);
                    };
                    let attr = vd.attributes().object_at_indexed_subscript(a.shader_location as usize);
                    attr.set_format(fmt);
                    attr.set_buffer_index(slot);
                    attr.set_offset(a.offset as usize);
                }
            }
        }
        d.set_vertex_descriptor(Some(&vd));
    }
    let mut depth_stencil_state = None;
    let mut writes_depth = false;
    let mut writes_stencil = false;
    if let Some(ds) = &desc.depth_stencil {
        let wgpu_ds_fmt = ds.format;
        let Some(mtl_ds_fmt) = try_pixel_format(wgpu_ds_fmt) else {
            shared.report(
                crate::types::ErrorFilter::Validation,
                format!("{label}: unsupported depth/stencil format {:?}", ds.format),
            );
            return RenderPipeline::new(device_id, None, layouts);
        };
        if ds.format.has_depth_aspect() {
            d.set_depth_attachment_pixel_format(mtl_ds_fmt);
        }
        if ds.format.has_stencil_aspect() {
            d.set_stencil_attachment_pixel_format(mtl_ds_fmt);
        }
        let ds_desc = MTLDepthStencilDescriptor::new();
        ds_desc.set_depth_compare_function(map_compare(
            ds.depth_compare.unwrap_or(types::CompareFunction::Always),
        ));
        let depth_write = ds.depth_write_enabled.unwrap_or(false);
        ds_desc.set_depth_write_enabled(depth_write);
        writes_depth = ds.format.has_depth_aspect() && !ds.is_depth_read_only();
        if ds.stencil.is_enabled() {
            let front = build_stencil_desc(&ds.stencil.front, ds.stencil.read_mask, ds.stencil.write_mask);
            let back = build_stencil_desc(&ds.stencil.back, ds.stencil.read_mask, ds.stencil.write_mask);
            ds_desc.set_front_face_stencil(Some(&front));
            ds_desc.set_back_face_stencil(Some(&back));
        }
        writes_stencil = ds.format.has_stencil_aspect() && !ds.is_stencil_read_only(desc.primitive.cull_mode);
        let Some(mtl_ds) = shared.device.new_depth_stencil_state(&ds_desc) else {
            shared.report(
                crate::types::ErrorFilter::OutOfMemory,
                format!("{label}: Metal could not create depth stencil state"),
            );
            return RenderPipeline::new(device_id, None, layouts);
        };
        let bias = crate::types::DepthBiasState {
            constant: ds.bias.constant,
            slope_scale: ds.bias.slope_scale,
            clamp: ds.bias.clamp,
        };
        depth_stencil_state = Some((mtl_ds, bias));
    }
    d.set_input_primitive_topology(class);
    d.set_raster_sample_count(desc.multisample.count.max(1) as usize);
    d.set_alpha_to_coverage_enabled(desc.multisample.alpha_to_coverage_enabled);
    let state = match shared.device.new_render_pipeline_state(
        &d,
        MTLPipelineOption::empty(),
        None,
    ) {
        Ok(s) => s,
        Err(err) => {
            shared.report(crate::types::ErrorFilter::Internal, format!("{label}: {}", super::super::error_string(err)));
            return RenderPipeline::new(device_id, None, layouts);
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
    let pass_context = super::super::pass::PassContext::new(
        &color_buf[..color_len],
        desc.depth_stencil.as_ref().map(|ds| ds.format),
        desc.multisample.count.max(1),
        desc.multiview_mask,
        !writes_depth,
        !writes_stencil,
    );
    RenderPipeline::new(device_id, Some(Arc::new(RawRenderPipeline {
            shared: Arc::clone(shared),
            raw: Arc::new(PipelineRaw {
                device_id,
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
                required_vertex_slots,
                sized,
                _live: Some(Live::new(&shared.render_pipelines)),
            }),
        })), layouts)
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
) -> Retained<MTLStencilDescriptor> {
    let d = MTLStencilDescriptor::new();
    d.set_stencil_compare_function(map_compare(face.compare));
    d.set_read_mask(read_mask);
    d.set_write_mask(write_mask);
    d.set_stencil_failure_operation(map_stencil_op(face.fail_op));
    d.set_depth_failure_operation(map_stencil_op(face.depth_fail_op));
    d.set_depth_stencil_pass_operation(map_stencil_op(face.pass_op));
    d
}