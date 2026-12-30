//! Objective-C wrappers for [`MTLRenderCommandEncoder`].

use core::ffi::c_void;

use crate::macros::opt_ptr;
use crate::msg_send;
use crate::runtime::{NSInteger, NSUInteger, objc_bool};

use super::enums::{
    MTLCullMode, MTLDepthClipMode, MTLIndexType, MTLPrimitiveType, MTLRenderStages,
    MTLResourceUsage, MTLTriangleFillMode,
    MTLVisibilityResultMode, MTLWinding,
};
use super::objects::{
    MTLBuffer, MTLCounterSampleBuffer, MTLDepthStencilState, MTLRenderCommandEncoder,
    MTLRenderPipelineState, MTLSamplerState, MTLTexture,
};
use super::types::{MTLScissorRect, MTLViewport};

impl MTLRenderCommandEncoder {
    /// Sets the active render pipeline state.
    #[inline]
    pub fn set_render_pipeline_state(&self, state: &MTLRenderPipelineState) {
        // SAFETY: `self` and `state` are valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setRenderPipelineState: state.as_ptr()];
        }
    }

    /// Copies up to 4 KiB of inline vertex constant data into slot `index`.
    ///
    /// # Safety
    ///
    /// `bytes` must be valid for reading `length` bytes, and `index` must be in bounds.
    #[inline]
    pub unsafe fn set_vertex_bytes(
        &self,
        bytes: *const c_void,
        length: NSUInteger,
        index: NSUInteger,
    ) {
        // SAFETY: `self` is valid; caller guarantees `bytes` and `index`.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                setVertexBytes: bytes,
                length: length,
                atIndex: index,
            ];
        }
    }

    /// Binds a vertex buffer at `index` with byte `offset`.
    ///
    /// # Safety
    ///
    /// `offset` and `index` must satisfy Metal validation rules for the bound shader.
    #[inline]
    pub unsafe fn set_vertex_buffer(
        &self,
        buffer: Option<&MTLBuffer>,
        offset: NSUInteger,
        index: NSUInteger,
    ) {
        // SAFETY: `self` is valid; caller guarantees `offset` and `index`.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                setVertexBuffer: opt_ptr(buffer),
                offset: offset,
                atIndex: index,
            ];
        }
    }

    /// Binds a vertex texture at `index`.
    ///
    /// # Safety
    ///
    /// `index` must be within Metal's texture argument table limit.
    #[inline]
    pub unsafe fn set_vertex_texture(&self, texture: Option<&MTLTexture>, index: NSUInteger) {
        // SAFETY: `self` is valid; caller guarantees `index`.
        unsafe {
            let (): () =
                msg_send![self.as_objc_ptr(), setVertexTexture: opt_ptr(texture), atIndex: index];
        }
    }

    /// Binds a vertex sampler state at `index`.
    ///
    /// # Safety
    ///
    /// `index` must be within Metal's sampler argument table limit.
    #[inline]
    pub unsafe fn set_vertex_sampler_state(
        &self,
        sampler: Option<&MTLSamplerState>,
        index: NSUInteger,
    ) {
        // SAFETY: `self` is valid; caller guarantees `index`.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                setVertexSamplerState: opt_ptr(sampler),
                atIndex: index,
            ];
        }
    }

    /// Copies up to 4 KiB of inline fragment constant data into slot `index`.
    ///
    /// # Safety
    ///
    /// `bytes` must be valid for reading `length` bytes, and `index` must be in bounds.
    #[inline]
    pub unsafe fn set_fragment_bytes(
        &self,
        bytes: *const c_void,
        length: NSUInteger,
        index: NSUInteger,
    ) {
        // SAFETY: `self` is valid; caller guarantees `bytes` and `index`.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                setFragmentBytes: bytes,
                length: length,
                atIndex: index,
            ];
        }
    }

    /// Binds a fragment buffer at `index` with byte `offset`.
    ///
    /// # Safety
    ///
    /// `offset` and `index` must satisfy Metal validation rules for the bound shader.
    #[inline]
    pub unsafe fn set_fragment_buffer(
        &self,
        buffer: Option<&MTLBuffer>,
        offset: NSUInteger,
        index: NSUInteger,
    ) {
        // SAFETY: `self` is valid; caller guarantees `offset` and `index`.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                setFragmentBuffer: opt_ptr(buffer),
                offset: offset,
                atIndex: index,
            ];
        }
    }

    /// Binds a fragment texture at `index`.
    ///
    /// # Safety
    ///
    /// `index` must be within Metal's texture argument table limit.
    #[inline]
    pub unsafe fn set_fragment_texture(&self, texture: Option<&MTLTexture>, index: NSUInteger) {
        // SAFETY: `self` is valid; caller guarantees `index`.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                setFragmentTexture: opt_ptr(texture),
                atIndex: index,
            ];
        }
    }

    /// Declares that `texture` is accessed through an argument buffer during `stages`.
    ///
    /// # Safety
    ///
    /// `texture` must belong to the same `MTLDevice` and remain alive until the command buffer
    /// completes.
    #[inline]
    pub unsafe fn use_texture_resource(
        &self,
        texture: &MTLTexture,
        usage: MTLResourceUsage,
        stages: MTLRenderStages,
    ) {
        // SAFETY: `self` and `texture` are valid; caller keeps `texture` alive through completion.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                useResource: texture.as_objc_ptr(),
                usage: usage,
                stages: stages,
            ];
        }
    }

    /// Binds a fragment sampler state at `index`.
    ///
    /// # Safety
    ///
    /// `index` must be within Metal's sampler argument table limit.
    #[inline]
    pub unsafe fn set_fragment_sampler_state(
        &self,
        sampler: Option<&MTLSamplerState>,
        index: NSUInteger,
    ) {
        // SAFETY: `self` is valid; caller guarantees `index`.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                setFragmentSamplerState: opt_ptr(sampler),
                atIndex: index,
            ];
        }
    }

    /// Sets the render viewport.
    ///
    /// # Safety
    ///
    /// `viewport` must have finite coordinates with non-negative `width` and `height`
    /// and `znear`/`zfar` within `0.0..=1.0`, and encoding must still be active.
    #[inline]
    pub unsafe fn set_viewport(&self, viewport: MTLViewport) {
        // SAFETY: `self` is valid; caller guarantees valid `viewport` bounds and active encoding.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setViewport: viewport];
        }
    }

    /// Sets the scissor rectangle.
    ///
    /// # Safety
    ///
    /// `rect.x + rect.width` and `rect.y + rect.height` must not overflow and
    /// must be within the render pass target dimensions, and encoding must still
    /// be active.
    #[inline]
    pub unsafe fn set_scissor_rect(&self, rect: MTLScissorRect) {
        // SAFETY: `self` is valid; caller guarantees `rect` fits within the render pass target and active encoding.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setScissorRect: rect];
        }
    }

    /// Sets the front-facing triangle winding order.
    #[inline]
    pub fn set_front_facing_winding(&self, winding: MTLWinding) {
        // SAFETY: `self` is a valid `MTLRenderCommandEncoder`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setFrontFacingWinding: winding];
        }
    }

    /// Sets the face culling mode.
    #[inline]
    pub fn set_cull_mode(&self, mode: MTLCullMode) {
        // SAFETY: `self` is a valid `MTLRenderCommandEncoder`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setCullMode: mode];
        }
    }

    /// Sets the depth clip/clamp mode.
    #[inline]
    pub fn set_depth_clip_mode(&self, mode: MTLDepthClipMode) {
        // SAFETY: `self` is a valid `MTLRenderCommandEncoder`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setDepthClipMode: mode];
        }
    }

    /// Sets depth bias parameters.
    #[inline]
    pub fn set_depth_bias(&self, depth_bias: f32, slope_scale: f32, clamp: f32) {
        // SAFETY: `self` is a valid `MTLRenderCommandEncoder`.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                setDepthBias: depth_bias,
                slopeScale: slope_scale,
                clamp: clamp,
            ];
        }
    }

    /// Sets the polygon fill mode.
    #[inline]
    pub fn set_triangle_fill_mode(&self, mode: MTLTriangleFillMode) {
        // SAFETY: `self` is a valid `MTLRenderCommandEncoder`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setTriangleFillMode: mode];
        }
    }

    /// Sets the active depth-stencil state.
    #[inline]
    pub fn set_depth_stencil_state(&self, state: Option<&MTLDepthStencilState>) {
        // SAFETY: `self` and optional `state` are valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setDepthStencilState: opt_ptr(state)];
        }
    }

    /// Sets the stencil reference value.
    #[inline]
    pub fn set_stencil_reference_value(&self, value: u32) {
        // SAFETY: `self` is a valid `MTLRenderCommandEncoder`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setStencilReferenceValue: value];
        }
    }

    /// Sets the constant blend color.
    #[inline]
    pub fn set_blend_color(&self, red: f32, green: f32, blue: f32, alpha: f32) {
        // SAFETY: `self` is a valid `MTLRenderCommandEncoder`.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                setBlendColorRed: red,
                green: green,
                blue: blue,
                alpha: alpha,
            ];
        }
    }

    /// Configures occlusion visibility query recording at byte `offset`.
    ///
    /// # Safety
    ///
    /// `mode` must be a valid [`MTLVisibilityResultMode`] (`Disabled`, `Boolean`, or `Counting`),
    /// and `offset` must be a multiple of 8 bytes. When `mode != MTLVisibilityResultMode::Disabled`,
    /// the [`MTLRenderPassDescriptor`](super::MTLRenderPassDescriptor) used to create this encoder
    /// must have a valid `visibilityResultBuffer` attached and `offset + 8` must not exceed that
    /// buffer's length.
    #[inline]
    pub unsafe fn set_visibility_result_mode(
        &self,
        mode: MTLVisibilityResultMode,
        offset: NSUInteger,
    ) {
        // SAFETY: `self` is a valid `MTLRenderCommandEncoder`; caller guarantees `mode`, an
        // 8-byte-aligned `offset`, and an attached `visibilityResultBuffer` in bounds when enabled.
        unsafe {
            let (): () =
                msg_send![self.as_objc_ptr(), setVisibilityResultMode: mode, offset: offset];
        }
    }

    /// Encodes a non-indexed instanced draw call.
    ///
    /// # Safety
    ///
    /// All bound pipeline state and vertex/resource buffers must be valid for the draw range.
    #[inline]
    pub unsafe fn draw_primitives(
        &self,
        primitive_type: MTLPrimitiveType,
        vertex_start: NSUInteger,
        vertex_count: NSUInteger,
        instance_count: NSUInteger,
        base_instance: NSUInteger,
    ) {
        // SAFETY: Caller guarantees valid bound state and ranges.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                drawPrimitives: primitive_type,
                vertexStart: vertex_start,
                vertexCount: vertex_count,
                instanceCount: instance_count,
                baseInstance: base_instance,
            ];
        }
    }

    /// Encodes an indirect non-indexed draw call.
    ///
    /// # Safety
    ///
    /// `indirect_buffer` must hold valid draw arguments at `indirect_buffer_offset`.
    #[inline]
    pub unsafe fn draw_primitives_indirect(
        &self,
        primitive_type: MTLPrimitiveType,
        indirect_buffer: &MTLBuffer,
        indirect_buffer_offset: NSUInteger,
    ) {
        // SAFETY: Caller guarantees valid bound state and indirect buffer range.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                drawPrimitives: primitive_type,
                indirectBuffer: indirect_buffer.as_ptr(),
                indirectBufferOffset: indirect_buffer_offset,
            ];
        }
    }

    /// Encodes an indexed instanced draw call.
    ///
    /// # Safety
    ///
    /// `index_buffer` and all bound resources must be valid for the draw range.
    #[inline]
    pub unsafe fn draw_indexed_primitives(
        &self,
        primitive_type: MTLPrimitiveType,
        index_count: NSUInteger,
        index_type: MTLIndexType,
        index_buffer: &MTLBuffer,
        index_buffer_offset: NSUInteger,
        instance_count: NSUInteger,
        base_vertex: NSInteger,
        base_instance: NSUInteger,
    ) {
        // SAFETY: Caller guarantees valid bound state and index/vertex ranges.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                drawIndexedPrimitives: primitive_type,
                indexCount: index_count,
                indexType: index_type,
                indexBuffer: index_buffer.as_ptr(),
                indexBufferOffset: index_buffer_offset,
                instanceCount: instance_count,
                baseVertex: base_vertex,
                baseInstance: base_instance,
            ];
        }
    }

    /// Encodes an indirect indexed draw call.
    ///
    /// # Safety
    ///
    /// `index_buffer`, `indirect_buffer`, and bound resources must be valid.
    #[inline]
    pub unsafe fn draw_indexed_primitives_indirect(
        &self,
        primitive_type: MTLPrimitiveType,
        index_type: MTLIndexType,
        index_buffer: &MTLBuffer,
        index_buffer_offset: NSUInteger,
        indirect_buffer: &MTLBuffer,
        indirect_buffer_offset: NSUInteger,
    ) {
        // SAFETY: Caller guarantees valid bound state and buffer ranges.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                drawIndexedPrimitives: primitive_type,
                indexType: index_type,
                indexBuffer: index_buffer.as_ptr(),
                indexBufferOffset: index_buffer_offset,
                indirectBuffer: indirect_buffer.as_ptr(),
                indirectBufferOffset: indirect_buffer_offset,
            ];
        }
    }

    /// Records a counter sample into `sample_buffer` at `sample_index`.
    ///
    /// # Safety
    ///
    /// `sample_index` must be in bounds of `sample_buffer`.
    #[inline]
    pub unsafe fn sample_counters_in_buffer(
        &self,
        sample_buffer: &MTLCounterSampleBuffer,
        sample_index: NSUInteger,
        barrier: bool,
    ) {
        // SAFETY: `self` and `sample_buffer` are valid; caller guarantees `sample_index`.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                sampleCountersInBuffer: sample_buffer.as_ptr(),
                atSampleIndex: sample_index,
                withBarrier: objc_bool(barrier),
            ];
        }
    }
}
