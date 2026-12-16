//! Compact, stable `#[wasm_bindgen]` WebGPU IDL bindings for the exact browser subset Rune uses.
//!
//! Requires zero `--cfg=web_sys_unstable_apis` `RUSTFLAGS` and replaces 125 generated
//! `webgpu_sys/gen_Gpu*.rs` files with direct typed extern interfaces, cached `Atom` dictionary
//! builders, and stateless hot-path ES module helpers (`hot.js`).

use js_sys::{Array, ArrayBuffer, Object, Promise, Reflect, Set, Uint32Array};
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;

use super::cache::{Atom, with_atom, with_cached_str, with_fresh_str};

#[wasm_bindgen]
extern "C" {
    #[derive(Clone, Debug)]
    #[wasm_bindgen(js_name = GPU)]
    pub type Gpu;
    #[wasm_bindgen(method, js_name = requestAdapter)]
    pub fn request_adapter_with_options(this: &Gpu, options: &Object) -> Promise;
    #[wasm_bindgen(method, js_name = getPreferredCanvasFormat)]
    pub fn get_preferred_canvas_format(this: &Gpu) -> String;
    #[wasm_bindgen(method, getter, js_name = wgslLanguageFeatures)]
    pub fn wgsl_language_features(this: &Gpu) -> JsValue;

    #[derive(Clone, Debug)]
    #[wasm_bindgen(js_name = GPUAdapter)]
    pub type GpuAdapter;
    #[wasm_bindgen(method, getter)]
    pub fn features(this: &GpuAdapter) -> Set;
    #[wasm_bindgen(method, getter)]
    pub fn limits(this: &GpuAdapter) -> Object;
    #[wasm_bindgen(method, getter)]
    pub fn info(this: &GpuAdapter) -> JsValue;
    #[wasm_bindgen(method, js_name = requestDevice)]
    pub fn request_device_with_descriptor(this: &GpuAdapter, descriptor: &Object) -> Promise;

    #[derive(Clone, Debug)]
    #[wasm_bindgen(js_name = GPUAdapterInfo)]
    pub type GpuAdapterInfo;
    #[wasm_bindgen(method, getter)]
    pub fn vendor(this: &GpuAdapterInfo) -> String;
    #[wasm_bindgen(method, getter)]
    pub fn architecture(this: &GpuAdapterInfo) -> String;
    #[wasm_bindgen(method, getter)]
    pub fn device(this: &GpuAdapterInfo) -> String;
    #[wasm_bindgen(method, getter)]
    pub fn description(this: &GpuAdapterInfo) -> String;
    #[wasm_bindgen(method, getter, js_name = isFallbackAdapter)]
    pub fn is_fallback_adapter(this: &GpuAdapterInfo) -> JsValue;

    #[derive(Clone, Debug)]
    #[wasm_bindgen(extends = web_sys::EventTarget, js_name = GPUDevice)]
    pub type GpuDevice;
    #[wasm_bindgen(method, getter)]
    pub fn features(this: &GpuDevice) -> Set;
    #[wasm_bindgen(method, getter)]
    pub fn limits(this: &GpuDevice) -> Object;
    #[wasm_bindgen(method, getter)]
    pub fn queue(this: &GpuDevice) -> GpuQueue;
    #[wasm_bindgen(method, getter)]
    pub fn lost(this: &GpuDevice) -> Promise;
    #[wasm_bindgen(method)]
    pub fn destroy(this: &GpuDevice);
    #[wasm_bindgen(method, js_name = createBuffer)]
    pub fn create_buffer(this: &GpuDevice, descriptor: &Object) -> GpuBuffer;
    #[wasm_bindgen(method, js_name = createTexture)]
    pub fn create_texture(this: &GpuDevice, descriptor: &Object) -> GpuTexture;
    #[wasm_bindgen(method, js_name = createSampler)]
    pub fn create_sampler(this: &GpuDevice, descriptor: &Object) -> GpuSampler;
    #[wasm_bindgen(method, js_name = importExternalTexture)]
    pub fn import_external_texture(this: &GpuDevice, descriptor: &Object) -> GpuExternalTexture;
    #[wasm_bindgen(method, js_name = createBindGroupLayout)]
    pub fn create_bind_group_layout(this: &GpuDevice, descriptor: &Object) -> GpuBindGroupLayout;
    #[wasm_bindgen(method, js_name = createPipelineLayout)]
    pub fn create_pipeline_layout(this: &GpuDevice, descriptor: &Object) -> GpuPipelineLayout;
    #[wasm_bindgen(method, js_name = createShaderModule)]
    pub fn create_shader_module(this: &GpuDevice, descriptor: &Object) -> GpuShaderModule;
    #[wasm_bindgen(method, js_name = createComputePipeline)]
    pub fn create_compute_pipeline(this: &GpuDevice, descriptor: &Object) -> GpuComputePipeline;
    #[wasm_bindgen(method, js_name = createRenderPipeline)]
    pub fn create_render_pipeline(this: &GpuDevice, descriptor: &Object) -> GpuRenderPipeline;
    #[wasm_bindgen(method, js_name = createComputePipelineAsync)]
    pub fn create_compute_pipeline_async(this: &GpuDevice, descriptor: &Object) -> Promise;
    #[wasm_bindgen(method, js_name = createRenderPipelineAsync)]
    pub fn create_render_pipeline_async(this: &GpuDevice, descriptor: &Object) -> Promise;
    #[wasm_bindgen(method, js_name = createCommandEncoder)]
    pub fn create_command_encoder_empty(this: &GpuDevice) -> GpuCommandEncoder;
    #[wasm_bindgen(method, js_name = createRenderBundleEncoder)]
    pub fn create_render_bundle_encoder(this: &GpuDevice, descriptor: &Object) -> GpuRenderBundleEncoder;
    #[wasm_bindgen(method, js_name = createQuerySet)]
    pub fn create_query_set(this: &GpuDevice, descriptor: &Object) -> GpuQuerySet;
    #[wasm_bindgen(method, js_name = pushErrorScope)]
    pub fn push_error_scope(this: &GpuDevice, filter: &JsValue);
    #[wasm_bindgen(method, js_name = popErrorScope)]
    pub fn pop_error_scope(this: &GpuDevice) -> Promise;

    #[derive(Clone, Debug)]
    #[wasm_bindgen(js_name = GPUQueue)]
    pub type GpuQueue;
    #[wasm_bindgen(method)]
    pub fn submit(this: &GpuQueue, command_buffers: &Array);
    #[wasm_bindgen(method, js_name = onSubmittedWorkDone)]
    pub fn on_submitted_work_done(this: &GpuQueue) -> Promise;
    #[wasm_bindgen(method, js_name = writeBuffer)]
    pub fn write_buffer_with_byte_offset_and_byte_length(
        this: &GpuQueue, buffer: &GpuBuffer, buffer_offset: f64, data: &JsValue, data_offset: f64, size: f64,
    );
    #[wasm_bindgen(method, js_name = copyExternalImageToTexture)]
    pub fn copy_external_image_to_texture(this: &GpuQueue, source: &Object, destination: &Object, copy_size: &Object);

    #[derive(Clone, Debug)]
    #[wasm_bindgen(js_name = GPUCanvasContext)]
    pub type GpuCanvasContext;
    #[wasm_bindgen(method, catch)]
    pub fn configure(this: &GpuCanvasContext, configuration: &Object) -> Result<(), JsValue>;
    #[wasm_bindgen(method, catch)]
    pub fn unconfigure(this: &GpuCanvasContext) -> Result<(), JsValue>;
    #[wasm_bindgen(method, catch, js_name = getCurrentTexture)]
    pub fn get_current_texture(this: &GpuCanvasContext) -> Result<GpuTexture, JsValue>;

    #[derive(Clone, Debug)]
    #[wasm_bindgen(js_name = GPUBuffer)]
    pub type GpuBuffer;
    #[wasm_bindgen(method, js_name = mapAsync)]
    pub fn map_async(this: &GpuBuffer, mode: u32, offset: f64, size: f64) -> Promise;
    #[wasm_bindgen(method, catch, js_name = getMappedRange)]
    pub fn get_mapped_range_with_offset_and_size(
        this: &GpuBuffer, offset: f64, size: f64,
    ) -> Result<ArrayBuffer, JsValue>;
    #[wasm_bindgen(method)]
    pub fn unmap(this: &GpuBuffer);
    #[wasm_bindgen(method)]
    pub fn destroy(this: &GpuBuffer);

    #[derive(Clone, Debug)]
    #[wasm_bindgen(js_name = GPUTexture)]
    pub type GpuTexture;
    #[wasm_bindgen(method, getter)]
    pub fn width(this: &GpuTexture) -> u32;
    #[wasm_bindgen(method, getter)]
    pub fn height(this: &GpuTexture) -> u32;
    #[wasm_bindgen(method, js_name = createView)]
    pub fn create_view_empty(this: &GpuTexture) -> GpuTextureView;
    #[wasm_bindgen(method, js_name = createView)]
    pub fn create_view_with_descriptor(this: &GpuTexture, descriptor: &Object) -> GpuTextureView;
    #[wasm_bindgen(method)]
    pub fn destroy(this: &GpuTexture);

    #[derive(Clone, Debug)]
    #[wasm_bindgen(js_name = GPUTextureView)]
    pub type GpuTextureView;
    #[derive(Clone, Debug)]
    #[wasm_bindgen(js_name = GPUSampler)]
    pub type GpuSampler;
    #[derive(Clone, Debug)]
    #[wasm_bindgen(js_name = GPUBindGroupLayout)]
    pub type GpuBindGroupLayout;
    #[derive(Clone, Debug)]
    #[wasm_bindgen(js_name = GPUBindGroup)]
    pub type GpuBindGroup;
    #[derive(Clone, Debug)]
    #[wasm_bindgen(js_name = GPUPipelineLayout)]
    pub type GpuPipelineLayout;

    #[derive(Clone, Debug)]
    #[wasm_bindgen(js_name = GPUShaderModule)]
    pub type GpuShaderModule;
    #[wasm_bindgen(method, js_name = getCompilationInfo)]
    pub fn get_compilation_info(this: &GpuShaderModule) -> Promise;

    #[derive(Clone, Debug)]
    #[wasm_bindgen(js_name = GPUCompilationInfo)]
    pub type GpuCompilationInfo;
    #[wasm_bindgen(method, getter)]
    pub fn messages(this: &GpuCompilationInfo) -> Array;

    #[derive(Clone, Debug)]
    #[wasm_bindgen(js_name = GPUCompilationMessage)]
    pub type GpuCompilationMessage;
    #[wasm_bindgen(method, getter)]
    pub fn message(this: &GpuCompilationMessage) -> String;
    #[wasm_bindgen(method, getter, js_name = type)]
    pub fn message_type(this: &GpuCompilationMessage) -> String;
    #[wasm_bindgen(method, getter, js_name = lineNum)]
    pub fn line_num(this: &GpuCompilationMessage) -> f64;
    #[wasm_bindgen(method, getter, js_name = linePos)]
    pub fn line_pos(this: &GpuCompilationMessage) -> f64;
    #[wasm_bindgen(method, getter)]
    pub fn offset(this: &GpuCompilationMessage) -> f64;
    #[wasm_bindgen(method, getter)]
    pub fn length(this: &GpuCompilationMessage) -> f64;

    #[derive(Clone, Debug)]
    #[wasm_bindgen(js_name = GPURenderPipeline)]
    pub type GpuRenderPipeline;
    #[wasm_bindgen(method, js_name = getBindGroupLayout)]
    pub fn get_bind_group_layout(this: &GpuRenderPipeline, index: u32) -> GpuBindGroupLayout;

    #[derive(Clone, Debug)]
    #[wasm_bindgen(js_name = GPUComputePipeline)]
    pub type GpuComputePipeline;
    #[wasm_bindgen(method, js_name = getBindGroupLayout)]
    pub fn get_bind_group_layout(this: &GpuComputePipeline, index: u32) -> GpuBindGroupLayout;

    #[derive(Clone, Debug)]
    #[wasm_bindgen(js_name = GPUCommandEncoder)]
    pub type GpuCommandEncoder;
    #[wasm_bindgen(method, js_name = beginRenderPass)]
    pub fn begin_render_pass(this: &GpuCommandEncoder, descriptor: &Object) -> GpuRenderPassEncoder;
    #[wasm_bindgen(method, js_name = beginComputePass)]
    pub fn begin_compute_pass(this: &GpuCommandEncoder, descriptor: &Object) -> GpuComputePassEncoder;
    #[wasm_bindgen(method, js_name = copyBufferToBuffer)]
    pub fn copy_buffer_to_buffer(
        this: &GpuCommandEncoder, src: &GpuBuffer, src_off: f64, dst: &GpuBuffer, dst_off: f64, size: f64,
    );
    #[wasm_bindgen(method, js_name = clearBuffer)]
    pub fn clear_buffer_with_offset_and_size(this: &GpuCommandEncoder, buffer: &GpuBuffer, offset: f64, size: f64);
    #[wasm_bindgen(method, js_name = resolveQuerySet)]
    pub fn resolve_query_set(
        this: &GpuCommandEncoder, qs: &GpuQuerySet, first: u32, count: u32, dst: &GpuBuffer, dst_off: f64,
    );
    #[wasm_bindgen(method, js_name = pushDebugGroup)]
    pub fn push_debug_group(this: &GpuCommandEncoder, group_label: &str);
    #[wasm_bindgen(method, js_name = popDebugGroup)]
    pub fn pop_debug_group(this: &GpuCommandEncoder);
    #[wasm_bindgen(method, js_name = insertDebugMarker)]
    pub fn insert_debug_marker(this: &GpuCommandEncoder, marker_label: &str);
    #[wasm_bindgen(method)]
    pub fn finish(this: &GpuCommandEncoder) -> GpuCommandBuffer;

    #[derive(Clone, Debug)]
    #[wasm_bindgen(js_name = GPUCommandBuffer)]
    pub type GpuCommandBuffer;

    #[derive(Clone, Debug)]
    #[wasm_bindgen(js_name = GPURenderPassEncoder)]
    pub type GpuRenderPassEncoder;
    #[wasm_bindgen(method, js_name = setPipeline)]
    pub fn set_pipeline(this: &GpuRenderPassEncoder, pipeline: &GpuRenderPipeline);
    #[wasm_bindgen(method, js_name = setBindGroup)]
    pub fn set_bind_group(this: &GpuRenderPassEncoder, index: u32, bind_group: Option<&GpuBindGroup>);
    #[wasm_bindgen(method, js_name = setBindGroup)]
    pub fn set_bind_group_with_offsets(
        this: &GpuRenderPassEncoder, index: u32, bind_group: Option<&GpuBindGroup>,
        offsets: &Uint32Array, start: u32, length: u32,
    );
    #[wasm_bindgen(method, js_name = setIndexBuffer)]
    pub fn set_index_buffer(this: &GpuRenderPassEncoder, buffer: &GpuBuffer, fmt: &JsValue, offset: f64, size: f64);
    #[wasm_bindgen(method, js_name = setVertexBuffer)]
    pub fn set_vertex_buffer(this: &GpuRenderPassEncoder, slot: u32, buffer: Option<&GpuBuffer>, offset: f64, size: f64);
    #[wasm_bindgen(method)]
    pub fn draw(this: &GpuRenderPassEncoder, verts: u32, insts: u32, first_vert: u32, first_inst: u32);
    #[wasm_bindgen(method, js_name = drawIndexed)]
    pub fn draw_indexed(
        this: &GpuRenderPassEncoder, idx_count: u32, insts: u32, first_idx: u32, base_vert: i32, first_inst: u32,
    );
    #[wasm_bindgen(method, js_name = drawIndirect)]
    pub fn draw_indirect(this: &GpuRenderPassEncoder, buffer: &GpuBuffer, offset: f64);
    #[wasm_bindgen(method, js_name = drawIndexedIndirect)]
    pub fn draw_indexed_indirect(this: &GpuRenderPassEncoder, buffer: &GpuBuffer, offset: f64);
    #[wasm_bindgen(method, js_name = setViewport)]
    pub fn set_viewport(this: &GpuRenderPassEncoder, x: f32, y: f32, w: f32, h: f32, min_d: f32, max_d: f32);
    #[wasm_bindgen(method, js_name = setScissorRect)]
    pub fn set_scissor_rect(this: &GpuRenderPassEncoder, x: u32, y: u32, w: u32, h: u32);
    #[wasm_bindgen(method, js_name = setBlendConstant)]
    pub fn set_blend_constant(this: &GpuRenderPassEncoder, color: &Array);
    #[wasm_bindgen(method, js_name = setStencilReference)]
    pub fn set_stencil_reference(this: &GpuRenderPassEncoder, reference: u32);
    #[wasm_bindgen(method, js_name = beginOcclusionQuery)]
    pub fn begin_occlusion_query(this: &GpuRenderPassEncoder, query_index: u32);
    #[wasm_bindgen(method, js_name = endOcclusionQuery)]
    pub fn end_occlusion_query(this: &GpuRenderPassEncoder);
    #[wasm_bindgen(method, js_name = executeBundles)]
    pub fn execute_bundles(this: &GpuRenderPassEncoder, bundles: &Array);
    #[wasm_bindgen(method, js_name = pushDebugGroup)]
    pub fn push_debug_group(this: &GpuRenderPassEncoder, group_label: &str);
    #[wasm_bindgen(method, js_name = popDebugGroup)]
    pub fn pop_debug_group(this: &GpuRenderPassEncoder);
    #[wasm_bindgen(method, js_name = insertDebugMarker)]
    pub fn insert_debug_marker(this: &GpuRenderPassEncoder, marker_label: &str);
    #[wasm_bindgen(method)]
    pub fn end(this: &GpuRenderPassEncoder);

    #[derive(Clone, Debug)]
    #[wasm_bindgen(js_name = GPUComputePassEncoder)]
    pub type GpuComputePassEncoder;
    #[wasm_bindgen(method, js_name = setPipeline)]
    pub fn set_pipeline(this: &GpuComputePassEncoder, pipeline: &GpuComputePipeline);
    #[wasm_bindgen(method, js_name = setBindGroup)]
    pub fn set_bind_group(this: &GpuComputePassEncoder, index: u32, bind_group: Option<&GpuBindGroup>);
    #[wasm_bindgen(method, js_name = setBindGroup)]
    pub fn set_bind_group_with_offsets(
        this: &GpuComputePassEncoder, index: u32, bind_group: Option<&GpuBindGroup>,
        offsets: &Uint32Array, start: u32, length: u32,
    );
    #[wasm_bindgen(method, js_name = dispatchWorkgroups)]
    pub fn dispatch_workgroups(this: &GpuComputePassEncoder, x: u32, y: u32, z: u32);
    #[wasm_bindgen(method, js_name = dispatchWorkgroupsIndirect)]
    pub fn dispatch_workgroups_indirect(this: &GpuComputePassEncoder, buffer: &GpuBuffer, offset: f64);
    #[wasm_bindgen(method, js_name = pushDebugGroup)]
    pub fn push_debug_group(this: &GpuComputePassEncoder, group_label: &str);
    #[wasm_bindgen(method, js_name = popDebugGroup)]
    pub fn pop_debug_group(this: &GpuComputePassEncoder);
    #[wasm_bindgen(method, js_name = insertDebugMarker)]
    pub fn insert_debug_marker(this: &GpuComputePassEncoder, marker_label: &str);
    #[wasm_bindgen(method)]
    pub fn end(this: &GpuComputePassEncoder);

    #[derive(Clone, Debug)]
    #[wasm_bindgen(js_name = GPURenderBundleEncoder)]
    pub type GpuRenderBundleEncoder;
    #[wasm_bindgen(method, js_name = setPipeline)]
    pub fn set_pipeline(this: &GpuRenderBundleEncoder, pipeline: &GpuRenderPipeline);
    #[wasm_bindgen(method, js_name = setBindGroup)]
    pub fn set_bind_group(this: &GpuRenderBundleEncoder, index: u32, bind_group: Option<&GpuBindGroup>);
    #[wasm_bindgen(method, js_name = setBindGroup)]
    pub fn set_bind_group_with_offsets(
        this: &GpuRenderBundleEncoder, index: u32, bind_group: Option<&GpuBindGroup>,
        offsets: &Uint32Array, start: u32, length: u32,
    );
    #[wasm_bindgen(method, js_name = setIndexBuffer)]
    pub fn set_index_buffer(this: &GpuRenderBundleEncoder, buffer: &GpuBuffer, fmt: &JsValue, offset: f64, size: f64);
    #[wasm_bindgen(method, js_name = setVertexBuffer)]
    pub fn set_vertex_buffer(this: &GpuRenderBundleEncoder, slot: u32, buffer: Option<&GpuBuffer>, offset: f64, size: f64);
    #[wasm_bindgen(method)]
    pub fn draw(this: &GpuRenderBundleEncoder, verts: u32, insts: u32, first_vert: u32, first_inst: u32);
    #[wasm_bindgen(method, js_name = drawIndexed)]
    pub fn draw_indexed(
        this: &GpuRenderBundleEncoder, idx_count: u32, insts: u32, first_idx: u32, base_vert: i32, first_inst: u32,
    );
    #[wasm_bindgen(method, js_name = drawIndirect)]
    pub fn draw_indirect(this: &GpuRenderBundleEncoder, buffer: &GpuBuffer, offset: f64);
    #[wasm_bindgen(method, js_name = drawIndexedIndirect)]
    pub fn draw_indexed_indirect(this: &GpuRenderBundleEncoder, buffer: &GpuBuffer, offset: f64);
    #[wasm_bindgen(method, js_name = pushDebugGroup)]
    pub fn push_debug_group(this: &GpuRenderBundleEncoder, group_label: &str);
    #[wasm_bindgen(method, js_name = popDebugGroup)]
    pub fn pop_debug_group(this: &GpuRenderBundleEncoder);
    #[wasm_bindgen(method, js_name = insertDebugMarker)]
    pub fn insert_debug_marker(this: &GpuRenderBundleEncoder, marker_label: &str);
    #[wasm_bindgen(method, js_name = finish)]
    pub fn finish_with_descriptor(this: &GpuRenderBundleEncoder, descriptor: &Object) -> GpuRenderBundle;

    #[derive(Clone, Debug)]
    #[wasm_bindgen(js_name = GPURenderBundle)]
    pub type GpuRenderBundle;

    #[derive(Clone, Debug)]
    #[wasm_bindgen(js_name = GPUQuerySet)]
    pub type GpuQuerySet;
    #[wasm_bindgen(method)]
    pub fn destroy(this: &GpuQuerySet);

    #[derive(Clone, Debug)]
    #[wasm_bindgen(js_name = GPUExternalTexture)]
    pub type GpuExternalTexture;

    #[derive(Clone, Debug)]
    #[wasm_bindgen(js_name = GPUDeviceLostInfo)]
    pub type GpuDeviceLostInfo;
    #[wasm_bindgen(method, getter)]
    pub fn reason(this: &GpuDeviceLostInfo) -> String;
    #[wasm_bindgen(method, getter)]
    pub fn message(this: &GpuDeviceLostInfo) -> String;

    #[derive(Clone, Debug)]
    #[wasm_bindgen(extends = web_sys::Event, js_name = GPUUncapturedErrorEvent)]
    pub type GpuUncapturedErrorEvent;
    #[wasm_bindgen(method, getter)]
    pub fn error(this: &GpuUncapturedErrorEvent) -> JsValue;
}

pub(crate) mod hot {
    use js_sys::Array;
    use wasm_bindgen::prelude::*;

    use super::{
        GpuBindGroup, GpuBindGroupLayout, GpuBuffer, GpuCommandEncoder, GpuDevice, GpuQueue,
        GpuRenderPassEncoder, GpuTexture, GpuTextureView,
    };

    #[wasm_bindgen(module = "/src/webgpu/hot.js")]
    extern "C" {
        #[wasm_bindgen(js_name = beginRenderPass1)]
        pub fn begin_render_pass_1(
            encoder: &GpuCommandEncoder,
            label: &JsValue,
            view: &GpuTextureView,
            has_depth_slice: bool,
            depth_slice: u32,
            resolve_target: Option<&GpuTextureView>,
            load_clear: bool,
            r: f64,
            g: f64,
            b: f64,
            a: f64,
            store_discard: bool,
        ) -> GpuRenderPassEncoder;

        #[wasm_bindgen(js_name = createViewFormat)]
        pub fn create_view_format(texture: &GpuTexture, format: &JsValue) -> GpuTextureView;

        #[wasm_bindgen(js_name = createCommandEncoderLabeled)]
        pub fn create_command_encoder_labeled(
            device: &GpuDevice,
            label: &JsValue,
        ) -> GpuCommandEncoder;

        #[wasm_bindgen(js_name = queueWriteTexture)]
        pub fn queue_write_texture(
            queue: &GpuQueue,
            texture: &GpuTexture,
            mip_level: u32,
            ox: u32,
            oy: u32,
            oz: u32,
            aspect: &JsValue,
            data: &JsValue,
            offset: f64,
            has_bpr: bool,
            bpr: u32,
            has_rpi: bool,
            rpi: u32,
            width: u32,
            height: u32,
            depth: u32,
        );

        #[wasm_bindgen(js_name = copyBufferToTexture)]
        pub fn copy_buffer_to_texture(
            encoder: &GpuCommandEncoder,
            buffer: &GpuBuffer,
            offset: f64,
            has_bpr: bool,
            bpr: u32,
            has_rpi: bool,
            rpi: u32,
            texture: &GpuTexture,
            mip_level: u32,
            ox: u32,
            oy: u32,
            oz: u32,
            aspect: &JsValue,
            width: u32,
            height: u32,
            depth: u32,
        );

        #[wasm_bindgen(js_name = copyTextureToBuffer)]
        pub fn copy_texture_to_buffer(
            encoder: &GpuCommandEncoder,
            texture: &GpuTexture,
            mip_level: u32,
            ox: u32,
            oy: u32,
            oz: u32,
            aspect: &JsValue,
            buffer: &GpuBuffer,
            offset: f64,
            has_bpr: bool,
            bpr: u32,
            has_rpi: bool,
            rpi: u32,
            width: u32,
            height: u32,
            depth: u32,
        );

        #[wasm_bindgen(js_name = copyTextureToTexture)]
        pub fn copy_texture_to_texture(
            encoder: &GpuCommandEncoder,
            src_tex: &GpuTexture,
            src_mip: u32,
            sx: u32,
            sy: u32,
            sz: u32,
            src_aspect: &JsValue,
            dst_tex: &GpuTexture,
            dst_mip: u32,
            dx: u32,
            dy: u32,
            dz: u32,
            dst_aspect: &JsValue,
            width: u32,
            height: u32,
            depth: u32,
        );

        #[wasm_bindgen(js_name = bindEntryResource)]
        pub fn bind_entry_resource(binding: u32, resource: &JsValue) -> JsValue;

        #[wasm_bindgen(js_name = bindEntryBuffer)]
        pub fn bind_entry_buffer(
            binding: u32,
            buffer: &GpuBuffer,
            offset: f64,
            has_size: bool,
            size: f64,
        ) -> JsValue;

        #[wasm_bindgen(js_name = createBindGroup)]
        pub fn create_bind_group(
            device: &GpuDevice,
            label: &JsValue,
            layout: &GpuBindGroupLayout,
            entries: &Array,
        ) -> GpuBindGroup;
    }
}

#[inline]
pub(crate) fn js_obj() -> Object { Object::new() }

#[inline]
pub(crate) fn set_prop(obj: &Object, key: Atom, value: &JsValue) {
    with_atom(key, |k| {
        let ok = Reflect::set(obj, k, value);
        debug_assert!(ok.is_ok(), "Reflect::set failed for key {}", key.as_str());
    });
}

#[inline]
pub(crate) fn set_atom(obj: &Object, key: Atom, value: Atom) {
    with_atom(key, |k| {
        with_atom(value, |v| {
            let ok = Reflect::set(obj, k, v);
            debug_assert!(ok.is_ok(), "Reflect::set failed for key {}", key.as_str());
        });
    });
}

#[inline]
pub(crate) fn set_cached_str(obj: &Object, key: Atom, value: &str) {
    with_atom(key, |k| {
        with_cached_str(value, |v| {
            let ok = Reflect::set(obj, k, v);
            debug_assert!(ok.is_ok(), "Reflect::set failed for key {}", key.as_str());
        });
    });
}

/// Decodes a large uncacheable string property directly (used exclusively for `Atom::Code` WGSL).
#[inline]
pub(crate) fn set_fresh_str(obj: &Object, key: Atom, value: &str) {
    with_atom(key, |k| {
        with_fresh_str(value, |v| {
            let ok = Reflect::set(obj, k, v);
            debug_assert!(ok.is_ok(), "Reflect::set failed for key {}", key.as_str());
        });
    });
}

/// Sets a dynamic-key numeric property (used for WGSL pipeline override `constants`).
#[inline]
pub(crate) fn set_dynamic_f64(obj: &Object, key: &str, value: f64) {
    with_cached_str(key, |k| {
        let ok = Reflect::set(obj, k, &JsValue::from_f64(value));
        debug_assert!(ok.is_ok(), "Reflect::set failed for key {key}");
    });
}

#[inline]
pub(crate) fn set_u32(obj: &Object, key: Atom, value: u32) { set_prop(obj, key, &JsValue::from_f64(f64::from(value))); }
#[inline]
pub(crate) fn set_i32(obj: &Object, key: Atom, value: i32) { set_prop(obj, key, &JsValue::from_f64(f64::from(value))); }
#[inline]
pub(crate) fn set_f64(obj: &Object, key: Atom, value: f64) { set_prop(obj, key, &JsValue::from_f64(value)); }
#[inline]
pub(crate) fn set_bool(obj: &Object, key: Atom, value: bool) { set_prop(obj, key, &JsValue::from_bool(value)); }
#[inline]
pub(crate) fn set_label(obj: &Object, label: Option<&str>) {
    if let Some(label) = label { set_cached_str(obj, Atom::Label, label); }
}

#[inline]
pub(crate) fn get_prop(obj: &JsValue, key: Atom) -> Option<JsValue> {
    if obj.is_null() || obj.is_undefined() { return None; }
    with_atom(key, |k| Reflect::get(obj, k).ok().filter(|v| !v.is_undefined() && !v.is_null()))
}

#[inline]
pub(crate) fn get_u32(obj: &JsValue, key: Atom) -> Option<u32> { get_prop(obj, key)?.as_f64().map(|v| v as u32) }
#[inline]
pub(crate) fn get_u64(obj: &JsValue, key: Atom) -> Option<u64> { get_prop(obj, key)?.as_f64().map(|v| v as u64) }
#[inline]
pub(crate) fn get_string(obj: &JsValue, key: Atom) -> Option<String> { get_prop(obj, key)?.as_string() }

/// Returns the live WebAssembly linear memory `ArrayBuffer` (or `SharedArrayBuffer`) backing Rust
/// slices for bounded `writeBuffer(buffer, offset, memory, ptr, len)` uploads.
///
/// Must NEVER be cached across calls because `memory.grow()` detaches the previous `ArrayBuffer`.
#[inline]
pub(crate) fn wasm_memory_buffer() -> JsValue {
    let mem: js_sys::WebAssembly::Memory = wasm_bindgen::memory().unchecked_into();
    mem.buffer()
}

/// Formats an arbitrary JS exception or error value into a concise diagnostic string.
pub(crate) fn js_error_message(err: &JsValue) -> String {
    if let Some(msg) = get_string(err, Atom::Message) {
        if let Some(name) = get_string(err, Atom::Name) {
            return format!("{name}: {msg}");
        }
        return msg;
    }
    err.as_string().unwrap_or_else(|| format!("{err:?}"))
}

pub(crate) fn build_extent_3d(extent: crate::types::Extent3d) -> Object {
    let obj = js_obj();
    set_u32(&obj, Atom::Width, extent.width);
    set_u32(&obj, Atom::Height, extent.height);
    set_u32(&obj, Atom::DepthOrArrayLayers, extent.depth_or_array_layers);
    obj
}

pub(crate) fn build_origin_2d(origin: crate::types::Origin2d) -> Object {
    let obj = js_obj();
    set_u32(&obj, Atom::X, origin.x);
    set_u32(&obj, Atom::Y, origin.y);
    obj
}

pub(crate) fn build_origin_3d(origin: crate::types::Origin3d) -> Object {
    let obj = js_obj();
    set_u32(&obj, Atom::X, origin.x);
    set_u32(&obj, Atom::Y, origin.y);
    set_u32(&obj, Atom::Z, origin.z);
    obj
}
