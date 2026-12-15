//! Shader modules with UTF-16 -> UTF-8 `getCompilationInfo()` mapping, bind-group layouts, bind
//! groups (retaining referenced buffers for deferred `.destroy()`), pipeline layouts, synchronous
//! render/compute pipelines, and first-class `create_render_pipeline_async` /
//! `create_compute_pipeline_async`.

use core::future::Future;
use core::num::NonZeroU32;
use std::rc::Rc;

use js_sys::{Array, Object};
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;

use crate::types::{
    BindGroupLayoutEntry, BindingType, BlendComponent, BlendState, BufferAddress, BufferSize,
    ColorTargetState, CompilationInfo, CompilationMessage, CompilationMessageType,
    DepthStencilState, Error, Label, MultisampleState, PipelineCacheDescriptor,
    PipelineCompilationOptions, PrimitiveState, ShaderModuleDescriptor, ShaderSource,
    StencilFaceState, VertexBufferLayout,
};

use super::bindings::{
    GpuBindGroup, GpuBindGroupLayout, GpuCompilationInfo, GpuCompilationMessage,
    GpuComputePipeline, GpuPipelineLayout, GpuRenderPipeline, GpuShaderModule, js_error_message,
    js_obj, set_bool, set_f64, set_i32, set_label, set_prop, set_str, set_u32,
};
use super::device::{WebGpuDevice, classify_gpu_error};
use super::resources::{WebGpuBuffer, WebGpuExternalTexture, WebGpuSampler, WebGpuTextureView};
use super::{
    blend_factor_to_webgpu, blend_operation_to_webgpu, buffer_binding_type_to_webgpu,
    compare_function_to_webgpu, cull_mode_to_webgpu, front_face_to_webgpu, index_format_to_webgpu,
    map_compilation_location, primitive_topology_to_webgpu, sampler_binding_type_to_webgpu,
    stencil_operation_to_webgpu, storage_texture_access_to_webgpu, texture_format_to_webgpu,
    texture_sample_type_to_webgpu, texture_view_dimension_to_webgpu, vertex_format_to_webgpu,
    vertex_step_mode_to_webgpu,
};

/// Browser WebGPU manages pipeline caching internally; kept as a zero-size handle for API symmetry.
#[derive(Clone, Debug, Default)]
pub struct PipelineCache;

impl PipelineCache {
    #[must_use]
    pub fn get_data(&self) -> Option<Vec<u8>> { None }
}

/// Concrete browser `GPUShaderModule` handle.
#[derive(Clone, Debug)]
pub struct WebGpuShaderModule {
    raw: Rc<GpuShaderModule>,
    source: Rc<str>,
}

impl PartialEq for WebGpuShaderModule {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.raw, &other.raw)
    }
}
impl Eq for WebGpuShaderModule {}

impl WebGpuShaderModule {
    #[inline]
    pub(crate) fn raw(&self) -> &GpuShaderModule { &self.raw }

    /// Queries browser shader compilation diagnostics, translating UTF-16 spans into UTF-8 bytes
    /// and surfacing rejected `getCompilationInfo()` promises as an error message.
    pub fn get_compilation_info(&self) -> impl Future<Output = CompilationInfo> + 'static {
        let promise = self.raw.get_compilation_info();
        let source = Rc::clone(&self.source);
        async move {
            let val = match JsFuture::from(promise).await {
                Ok(v) => v,
                Err(err) => {
                    return CompilationInfo {
                        messages: vec![CompilationMessage {
                            message: format!(
                                "GPUShaderModule.getCompilationInfo() rejected: {}",
                                js_error_message(&err)
                            ),
                            message_type: CompilationMessageType::Error,
                            location: None,
                        }],
                    };
                }
            };
            let info: GpuCompilationInfo = val.unchecked_into();
            let raw_messages = info.messages();
            let mut messages = Vec::with_capacity(raw_messages.length() as usize);
            for item in raw_messages.iter() {
                let msg: GpuCompilationMessage = item.unchecked_into();
                let message_type = match msg.message_type().as_str() {
                    "error" => CompilationMessageType::Error,
                    "warning" => CompilationMessageType::Warning,
                    _ => CompilationMessageType::Info,
                };
                let line_num = msg.line_num().max(0.0) as u32;
                let line_pos = msg.line_pos().max(0.0) as u32;
                let offset = msg.offset().max(0.0) as u32;
                let length = msg.length().max(0.0) as u32;
                let location = if line_num > 0 || offset > 0 || length > 0 {
                    Some(map_compilation_location(&source, line_num, line_pos, offset, length))
                } else {
                    None
                };
                messages.push(CompilationMessage {
                    message: msg.message(),
                    message_type,
                    location,
                });
            }
            CompilationInfo { messages }
        }
    }
}

/// Concrete browser `GPUBindGroupLayout` handle.
#[derive(Clone, Debug)]
pub struct WebGpuBindGroupLayout {
    pub(crate) raw: Rc<GpuBindGroupLayout>,
}
impl PartialEq for WebGpuBindGroupLayout { fn eq(&self, o: &Self) -> bool { Rc::ptr_eq(&self.raw, &o.raw) } }
impl Eq for WebGpuBindGroupLayout {}
impl WebGpuBindGroupLayout {
    #[inline]
    pub(crate) fn raw(&self) -> &GpuBindGroupLayout { &self.raw }
}

/// Concrete browser `GPUBindGroup` handle carrying referenced buffers for deferred `.destroy()`.
#[derive(Clone, Debug)]
pub struct WebGpuBindGroup {
    pub(crate) raw: Rc<GpuBindGroup>,
    pub(crate) buffers: Rc<[WebGpuBuffer]>,
}
impl PartialEq for WebGpuBindGroup { fn eq(&self, o: &Self) -> bool { Rc::ptr_eq(&self.raw, &o.raw) } }
impl Eq for WebGpuBindGroup {}
impl WebGpuBindGroup {
    #[inline]
    pub(crate) fn raw(&self) -> &GpuBindGroup { &self.raw }
    #[inline]
    pub(crate) fn buffers(&self) -> &[WebGpuBuffer] { &self.buffers }
}

/// Concrete browser `GPUPipelineLayout` handle.
#[derive(Clone, Debug)]
pub struct WebGpuPipelineLayout {
    pub(crate) raw: Rc<GpuPipelineLayout>,
}
impl PartialEq for WebGpuPipelineLayout { fn eq(&self, o: &Self) -> bool { Rc::ptr_eq(&self.raw, &o.raw) } }
impl Eq for WebGpuPipelineLayout {}
impl WebGpuPipelineLayout {
    #[inline]
    pub(crate) fn raw(&self) -> &GpuPipelineLayout { &self.raw }
}

/// Concrete browser `GPURenderPipeline` handle (never retains shader IR).
#[derive(Clone, Debug)]
pub struct WebGpuRenderPipeline {
    pub(crate) raw: Rc<GpuRenderPipeline>,
}
impl PartialEq for WebGpuRenderPipeline {
    fn eq(&self, other: &Self) -> bool { Rc::ptr_eq(&self.raw, &other.raw) }
}
impl Eq for WebGpuRenderPipeline {}

impl WebGpuRenderPipeline {
    #[inline]
    pub(crate) fn raw(&self) -> &GpuRenderPipeline { &self.raw }
    #[must_use]
    pub fn get_bind_group_layout(&self, index: u32) -> WebGpuBindGroupLayout {
        WebGpuBindGroupLayout { raw: Rc::new(self.raw.get_bind_group_layout(index)) }
    }
}

/// Concrete browser `GPUComputePipeline` handle (never retains shader IR).
#[derive(Clone, Debug)]
pub struct WebGpuComputePipeline {
    pub(crate) raw: Rc<GpuComputePipeline>,
}
impl PartialEq for WebGpuComputePipeline { fn eq(&self, o: &Self) -> bool { Rc::ptr_eq(&self.raw, &o.raw) } }
impl Eq for WebGpuComputePipeline {}
impl WebGpuComputePipeline {
    #[inline]
    pub(crate) fn raw(&self) -> &GpuComputePipeline { &self.raw }
    #[must_use]
    pub fn get_bind_group_layout(&self, index: u32) -> WebGpuBindGroupLayout {
        WebGpuBindGroupLayout { raw: Rc::new(self.raw.get_bind_group_layout(index)) }
    }
}

#[derive(Clone, Debug)]
pub struct BindGroupLayoutDescriptor<'a> {
    pub label: Label<'a>,
    pub entries: &'a [BindGroupLayoutEntry],
}

#[derive(Clone, Debug)]
pub struct BufferBinding<'a> {
    pub buffer: &'a WebGpuBuffer,
    pub offset: BufferAddress,
    pub size: Option<BufferSize>,
}

#[derive(Clone, Debug)]
pub enum BindingResource<'a> {
    Buffer(BufferBinding<'a>),
    Sampler(&'a WebGpuSampler),
    TextureView(&'a WebGpuTextureView),
    ExternalTexture(&'a WebGpuExternalTexture),
}

#[derive(Clone, Debug)]
pub struct BindGroupEntry<'a> {
    pub binding: u32,
    pub resource: BindingResource<'a>,
}

#[derive(Clone, Debug)]
pub struct BindGroupDescriptor<'a> {
    pub label: Label<'a>,
    pub layout: &'a WebGpuBindGroupLayout,
    pub entries: &'a [BindGroupEntry<'a>],
}

#[derive(Clone, Debug, Default)]
pub struct PipelineLayoutDescriptor<'a> {
    pub label: Label<'a>,
    pub bind_group_layouts: &'a [Option<&'a WebGpuBindGroupLayout>],
    pub immediate_size: u32,
}

#[derive(Clone, Debug)]
pub struct VertexState<'a> {
    pub module: &'a WebGpuShaderModule,
    pub entry_point: Option<&'a str>,
    pub compilation_options: PipelineCompilationOptions<'a>,
    pub buffers: &'a [Option<VertexBufferLayout<'a>>],
}

#[derive(Clone, Debug)]
pub struct FragmentState<'a> {
    pub module: &'a WebGpuShaderModule,
    pub entry_point: Option<&'a str>,
    pub compilation_options: PipelineCompilationOptions<'a>,
    pub targets: &'a [Option<ColorTargetState>],
}

#[derive(Clone, Debug)]
pub struct RenderPipelineDescriptor<'a> {
    pub label: Label<'a>,
    pub layout: Option<&'a WebGpuPipelineLayout>,
    pub vertex: VertexState<'a>,
    pub primitive: PrimitiveState,
    pub depth_stencil: Option<DepthStencilState>,
    pub multisample: MultisampleState,
    pub fragment: Option<FragmentState<'a>>,
    pub multiview_mask: Option<NonZeroU32>,
    pub cache: Option<&'a PipelineCache>,
}

#[derive(Clone, Debug)]
pub struct ComputePipelineDescriptor<'a> {
    pub label: Label<'a>,
    pub layout: Option<&'a WebGpuPipelineLayout>,
    pub module: &'a WebGpuShaderModule,
    pub entry_point: Option<&'a str>,
    pub compilation_options: PipelineCompilationOptions<'a>,
    pub cache: Option<&'a PipelineCache>,
}

impl WebGpuDevice {
    #[must_use]
    pub fn create_shader_module(&self, desc: ShaderModuleDescriptor<'_>) -> WebGpuShaderModule {
        let code = match &desc.source {
            ShaderSource::Wgsl(wgsl) => wgsl.as_ref(),
            ShaderSource::Dummy(_) => "",
        };
        let obj = js_obj();
        set_label(&obj, desc.label);
        set_str(&obj, "code", code);
        WebGpuShaderModule {
            raw: Rc::new(self.raw().create_shader_module(&obj)),
            source: Rc::from(code),
        }
    }

    #[must_use]
    pub fn create_bind_group_layout(
        &self,
        desc: &BindGroupLayoutDescriptor<'_>,
    ) -> WebGpuBindGroupLayout {
        let obj = js_obj();
        set_label(&obj, desc.label);
        let entries = Array::new_with_length(desc.entries.len() as u32);
        for (i, entry) in desc.entries.iter().enumerate() {
            entries.set(i as u32, build_bgl_entry(entry).into());
        }
        set_prop(&obj, "entries", entries.as_ref());
        WebGpuBindGroupLayout { raw: Rc::new(self.raw().create_bind_group_layout(&obj)) }
    }

    #[must_use]
    pub fn create_bind_group(&self, desc: &BindGroupDescriptor<'_>) -> WebGpuBindGroup {
        let obj = js_obj();
        set_label(&obj, desc.label);
        set_prop(&obj, "layout", desc.layout.raw().as_ref());
        let entries = Array::new_with_length(desc.entries.len() as u32);
        let mut buffers = Vec::new();
        for (i, entry) in desc.entries.iter().enumerate() {
            let e = js_obj();
            set_u32(&e, "binding", entry.binding);
            match &entry.resource {
                BindingResource::Buffer(buf) => {
                    if !buffers.iter().any(|b| b == buf.buffer) {
                        buffers.push(buf.buffer.clone());
                    }
                    let b = js_obj();
                    set_prop(&b, "buffer", buf.buffer.raw().as_ref());
                    set_f64(&b, "offset", buf.offset as f64);
                    if let Some(size) = buf.size {
                        set_f64(&b, "size", size.get() as f64);
                    }
                    set_prop(&e, "resource", b.as_ref());
                }
                BindingResource::Sampler(s) => set_prop(&e, "resource", s.raw().as_ref()),
                BindingResource::TextureView(v) => set_prop(&e, "resource", v.raw().as_ref()),
                BindingResource::ExternalTexture(t) => set_prop(&e, "resource", t.raw().as_ref()),
            }
            entries.set(i as u32, e.into());
        }
        set_prop(&obj, "entries", entries.as_ref());
        WebGpuBindGroup {
            raw: Rc::new(self.raw().create_bind_group(&obj)),
            buffers: Rc::from(buffers),
        }
    }

    #[must_use]
    pub fn create_pipeline_layout(
        &self,
        desc: &PipelineLayoutDescriptor<'_>,
    ) -> WebGpuPipelineLayout {
        let obj = js_obj();
        set_label(&obj, desc.label);
        let layouts = Array::new_with_length(desc.bind_group_layouts.len() as u32);
        for (i, bgl) in desc.bind_group_layouts.iter().enumerate() {
            match bgl {
                Some(layout) => layouts.set(i as u32, JsValue::from(layout.raw().clone())),
                None => layouts.set(i as u32, JsValue::NULL),
            }
        }
        set_prop(&obj, "bindGroupLayouts", layouts.as_ref());
        WebGpuPipelineLayout { raw: Rc::new(self.raw().create_pipeline_layout(&obj)) }
    }

    #[must_use]
    pub fn create_render_pipeline(
        &self,
        desc: &RenderPipelineDescriptor<'_>,
    ) -> WebGpuRenderPipeline {
        let js_desc = build_render_pipeline_descriptor(desc);
        WebGpuRenderPipeline { raw: Rc::new(self.raw().create_render_pipeline(&js_desc)) }
    }

    /// First-class asynchronous render pipeline compilation via `device.createRenderPipelineAsync`.
    pub fn create_render_pipeline_async(
        &self,
        desc: &RenderPipelineDescriptor<'_>,
    ) -> impl Future<Output = Result<WebGpuRenderPipeline, Error>> + 'static {
        let js_desc = build_render_pipeline_descriptor(desc);
        let promise = self.raw().create_render_pipeline_async(&js_desc);
        async move {
            let val = JsFuture::from(promise)
                .await
                .map_err(|err| classify_gpu_error(&err))?;
            Ok(WebGpuRenderPipeline { raw: Rc::new(val.unchecked_into()) })
        }
    }

    #[must_use]
    pub fn create_compute_pipeline(
        &self,
        desc: &ComputePipelineDescriptor<'_>,
    ) -> WebGpuComputePipeline {
        let js_desc = build_compute_pipeline_descriptor(desc);
        WebGpuComputePipeline { raw: Rc::new(self.raw().create_compute_pipeline(&js_desc)) }
    }

    /// First-class asynchronous compute pipeline compilation via `device.createComputePipelineAsync`.
    pub fn create_compute_pipeline_async(
        &self,
        desc: &ComputePipelineDescriptor<'_>,
    ) -> impl Future<Output = Result<WebGpuComputePipeline, Error>> + 'static {
        let js_desc = build_compute_pipeline_descriptor(desc);
        let promise = self.raw().create_compute_pipeline_async(&js_desc);
        async move {
            let val = JsFuture::from(promise)
                .await
                .map_err(|err| classify_gpu_error(&err))?;
            Ok(WebGpuComputePipeline { raw: Rc::new(val.unchecked_into()) })
        }
    }

    /// No-op pipeline cache creation matching the native signature.
    ///
    /// # Safety
    ///
    /// Browser WebGPU manages pipeline caching internally and ignores caller-provided binary blobs.
    #[allow(unsafe_code)]
    #[must_use]
    pub unsafe fn create_pipeline_cache(&self, _desc: &PipelineCacheDescriptor<'_>) -> PipelineCache {
        PipelineCache
    }
}

fn build_bgl_entry(entry: &BindGroupLayoutEntry) -> Object {
    let obj = js_obj();
    set_u32(&obj, "binding", entry.binding);
    set_u32(&obj, "visibility", entry.visibility.bits());
    match entry.ty {
        BindingType::Buffer { ty, has_dynamic_offset, min_binding_size } => {
            let b = js_obj();
            set_str(&b, "type", buffer_binding_type_to_webgpu(ty));
            set_bool(&b, "hasDynamicOffset", has_dynamic_offset);
            if let Some(size) = min_binding_size {
                set_f64(&b, "minBindingSize", size.get() as f64);
            }
            set_prop(&obj, "buffer", b.as_ref());
        }
        BindingType::Sampler(ty) => {
            let s = js_obj();
            set_str(&s, "type", sampler_binding_type_to_webgpu(ty));
            set_prop(&obj, "sampler", s.as_ref());
        }
        BindingType::Texture { sample_type, view_dimension, multisampled } => {
            let t = js_obj();
            set_str(&t, "sampleType", texture_sample_type_to_webgpu(sample_type));
            set_str(&t, "viewDimension", texture_view_dimension_to_webgpu(view_dimension));
            set_bool(&t, "multisampled", multisampled);
            set_prop(&obj, "texture", t.as_ref());
        }
        BindingType::StorageTexture { access, format, view_dimension } => {
            let st = js_obj();
            set_str(&st, "access", storage_texture_access_to_webgpu(access));
            if let Some(fmt) = texture_format_to_webgpu(format) {
                set_str(&st, "format", fmt);
            }
            set_str(&st, "viewDimension", texture_view_dimension_to_webgpu(view_dimension));
            set_prop(&obj, "storageTexture", st.as_ref());
        }
        BindingType::ExternalTexture => set_prop(&obj, "externalTexture", js_obj().as_ref()),
        BindingType::AccelerationStructure { .. } => {}
    }
    obj
}

fn build_constants(opts: &PipelineCompilationOptions<'_>) -> Option<Object> {
    if opts.constants.is_empty() { return None; }
    let obj = js_obj();
    for &(name, value) in opts.constants { set_f64(&obj, name, value); }
    Some(obj)
}

fn build_layout_value(layout: Option<&WebGpuPipelineLayout>) -> JsValue {
    match layout {
        Some(l) => JsValue::from(l.raw().clone()),
        None => JsValue::from_str("auto"),
    }
}

fn build_compute_pipeline_descriptor(desc: &ComputePipelineDescriptor<'_>) -> Object {
    let obj = js_obj();
    set_label(&obj, desc.label);
    set_prop(&obj, "layout", &build_layout_value(desc.layout));
    let stage = js_obj();
    set_prop(&stage, "module", desc.module.raw().as_ref());
    if let Some(ep) = desc.entry_point { set_str(&stage, "entryPoint", ep); }
    if let Some(consts) = build_constants(&desc.compilation_options) {
        set_prop(&stage, "constants", consts.as_ref());
    }
    set_prop(&obj, "compute", stage.as_ref());
    obj
}

fn build_render_pipeline_descriptor(desc: &RenderPipelineDescriptor<'_>) -> Object {
    let obj = js_obj();
    set_label(&obj, desc.label);
    set_prop(&obj, "layout", &build_layout_value(desc.layout));
    set_prop(&obj, "vertex", build_vertex_state(&desc.vertex).as_ref());

    let prim = js_obj();
    set_str(&prim, "topology", primitive_topology_to_webgpu(desc.primitive.topology));
    if let Some(idx_fmt) = desc.primitive.strip_index_format {
        set_str(&prim, "stripIndexFormat", index_format_to_webgpu(idx_fmt));
    }
    set_str(&prim, "frontFace", front_face_to_webgpu(desc.primitive.front_face));
    set_str(&prim, "cullMode", cull_mode_to_webgpu(desc.primitive.cull_mode));
    if desc.primitive.unclipped_depth { set_bool(&prim, "unclippedDepth", true); }
    set_prop(&obj, "primitive", prim.as_ref());

    if let Some(ds) = &desc.depth_stencil {
        set_prop(&obj, "depthStencil", build_depth_stencil(ds).as_ref());
    }

    let ms = js_obj();
    set_u32(&ms, "count", desc.multisample.count);
    set_u32(&ms, "mask", desc.multisample.mask as u32);
    set_bool(&ms, "alphaToCoverageEnabled", desc.multisample.alpha_to_coverage_enabled);
    set_prop(&obj, "multisample", ms.as_ref());

    if let Some(frag) = &desc.fragment {
        set_prop(&obj, "fragment", build_fragment_state(frag).as_ref());
    }
    obj
}

fn build_vertex_state(v: &VertexState<'_>) -> Object {
    let obj = js_obj();
    set_prop(&obj, "module", v.module.raw().as_ref());
    if let Some(ep) = v.entry_point { set_str(&obj, "entryPoint", ep); }
    if let Some(consts) = build_constants(&v.compilation_options) {
        set_prop(&obj, "constants", consts.as_ref());
    }
    let buffers = Array::new_with_length(v.buffers.len() as u32);
    for (i, layout) in v.buffers.iter().enumerate() {
        let val: JsValue = match layout {
            Some(vb) => build_vertex_buffer_layout(vb).into(),
            None => JsValue::NULL,
        };
        buffers.set(i as u32, val);
    }
    set_prop(&obj, "buffers", buffers.as_ref());
    obj
}

fn build_vertex_buffer_layout(layout: &VertexBufferLayout<'_>) -> Object {
    let obj = js_obj();
    set_f64(&obj, "arrayStride", layout.array_stride as f64);
    set_str(&obj, "stepMode", vertex_step_mode_to_webgpu(layout.step_mode));
    let attrs = Array::new_with_length(layout.attributes.len() as u32);
    for (i, attr) in layout.attributes.iter().enumerate() {
        let a = js_obj();
        if let Some(fmt) = vertex_format_to_webgpu(attr.format) { set_str(&a, "format", fmt); }
        set_f64(&a, "offset", attr.offset as f64);
        set_u32(&a, "shaderLocation", attr.shader_location);
        attrs.set(i as u32, a.into());
    }
    set_prop(&obj, "attributes", attrs.as_ref());
    obj
}

fn build_fragment_state(f: &FragmentState<'_>) -> Object {
    let obj = js_obj();
    set_prop(&obj, "module", f.module.raw().as_ref());
    if let Some(ep) = f.entry_point { set_str(&obj, "entryPoint", ep); }
    if let Some(consts) = build_constants(&f.compilation_options) {
        set_prop(&obj, "constants", consts.as_ref());
    }
    let targets = Array::new_with_length(f.targets.len() as u32);
    for (i, target) in f.targets.iter().enumerate() {
        match target {
            Some(t) => targets.set(i as u32, build_color_target(t).into()),
            None => targets.set(i as u32, JsValue::NULL),
        }
    }
    set_prop(&obj, "targets", targets.as_ref());
    obj
}

fn build_color_target(t: &ColorTargetState) -> Object {
    let obj = js_obj();
    if let Some(fmt) = texture_format_to_webgpu(t.format) { set_str(&obj, "format", fmt); }
    if let Some(blend) = &t.blend { set_prop(&obj, "blend", build_blend_state(blend).as_ref()); }
    set_u32(&obj, "writeMask", t.write_mask.bits());
    obj
}

fn build_blend_state(blend: &BlendState) -> Object {
    let obj = js_obj();
    set_prop(&obj, "color", build_blend_component(&blend.color).as_ref());
    set_prop(&obj, "alpha", build_blend_component(&blend.alpha).as_ref());
    obj
}

fn build_blend_component(c: &BlendComponent) -> Object {
    let obj = js_obj();
    set_str(&obj, "operation", blend_operation_to_webgpu(c.operation));
    set_str(&obj, "srcFactor", blend_factor_to_webgpu(c.src_factor));
    set_str(&obj, "dstFactor", blend_factor_to_webgpu(c.dst_factor));
    obj
}

fn build_depth_stencil(ds: &DepthStencilState) -> Object {
    let obj = js_obj();
    if let Some(fmt) = texture_format_to_webgpu(ds.format) { set_str(&obj, "format", fmt); }
    if let Some(write) = ds.depth_write_enabled { set_bool(&obj, "depthWriteEnabled", write); }
    if let Some(cmp) = ds.depth_compare { set_str(&obj, "depthCompare", compare_function_to_webgpu(cmp)); }
    set_prop(&obj, "stencilFront", build_stencil_face(&ds.stencil.front).as_ref());
    set_prop(&obj, "stencilBack", build_stencil_face(&ds.stencil.back).as_ref());
    set_u32(&obj, "stencilReadMask", ds.stencil.read_mask);
    set_u32(&obj, "stencilWriteMask", ds.stencil.write_mask);
    set_i32(&obj, "depthBias", ds.bias.constant);
    set_f64(&obj, "depthBiasSlopeScale", f64::from(ds.bias.slope_scale));
    set_f64(&obj, "depthBiasClamp", f64::from(ds.bias.clamp));
    obj
}

fn build_stencil_face(face: &StencilFaceState) -> Object {
    let obj = js_obj();
    set_str(&obj, "compare", compare_function_to_webgpu(face.compare));
    set_str(&obj, "failOp", stencil_operation_to_webgpu(face.fail_op));
    set_str(&obj, "depthFailOp", stencil_operation_to_webgpu(face.depth_fail_op));
    set_str(&obj, "passOp", stencil_operation_to_webgpu(face.pass_op));
    obj
}