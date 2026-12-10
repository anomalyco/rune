//! [`MetalPass`] as a `wgpu` render pass: wgpu calls forwarded to the pass's raw methods.

use std::ops::Range;

use objc2_metal::{MTLRenderCommandEncoder, MTLScissorRect, MTLViewport};
use wgpu::custom::*;

use crate::indirect::IndirectDrawKind;
use super::super::pipeline::RenderPipeline;
use super::super::query;
use super::super::resource::MetalBuffer;
use super::MetalPass;

fn unsupported(pass: &MetalPass, what: std::fmt::Arguments<'_>) {
    pass.shared_arc().report(wgpu::ErrorFilter::Validation, super::super::unsupported_message(what));
}

impl RenderPassInterface for MetalPass {
    fn set_pipeline(&mut self, pipeline: &DispatchRenderPipeline) {
        let Some(rp) = pipeline.as_custom::<RenderPipeline>() else { return self.report_foreign("set_pipeline", "pipeline") };
        self.set_pipeline_raw(&rp.raw);
    }
    fn set_bind_group(&mut self, index: u32, group: Option<&DispatchBindGroup>, offsets: &[wgpu::DynamicOffset]) {
        if self.raw.is_some() { self.bindings.set_bind_group(&self.rec, &mut self.keep, index, group, offsets); }
    }
    fn set_index_buffer(&mut self, buffer: &DispatchBuffer, format: wgpu::IndexFormat, offset: wgpu::BufferAddress, _: Option<wgpu::BufferSize>) {
        let Some(mb) = buffer.as_custom::<MetalBuffer>() else { return self.report_foreign("set_index_buffer", "buffer") };
        self.set_index_buffer_raw(&mb.store, format, offset);
    }
    fn set_vertex_buffer(&mut self, slot: u32, buffer: Option<&DispatchBuffer>, offset: wgpu::BufferAddress, _: Option<wgpu::BufferSize>) {
        let store = match buffer {
            Some(b) => match b.as_custom::<MetalBuffer>() {
                Some(mb) => Some(&mb.store),
                None => return self.report_foreign("set_vertex_buffer", "buffer"),
            },
            None => None,
        };
        self.set_vertex_buffer_raw(slot, store, offset);
    }
    fn set_immediates(&mut self, offset: u32, data: &[u8]) { self.set_immediates_raw(offset, data); }
    fn set_blend_constant(&mut self, c: wgpu::Color) {
        if let Some(enc) = &self.raw { enc.setBlendColorRed_green_blue_alpha(c.r as f32, c.g as f32, c.b as f32, c.a as f32); }
    }
    fn set_scissor_rect(&mut self, x: u32, y: u32, width: u32, height: u32) {
        if let Some(enc) = &self.raw { enc.setScissorRect(MTLScissorRect { x: x as usize, y: y as usize, width: width as usize, height: height as usize }); }
    }
    fn set_viewport(&mut self, x: f32, y: f32, width: f32, height: f32, min_depth: f32, max_depth: f32) {
        if let Some(enc) = &self.raw {
            enc.setViewport(MTLViewport { originX: x.into(), originY: y.into(), width: width.into(), height: height.into(), znear: min_depth.into(), zfar: max_depth.into() });
        }
    }
    fn set_stencil_reference(&mut self, reference: u32) { if let Some(enc) = &self.raw { enc.setStencilReferenceValue(reference); } }
    fn draw(&mut self, vertices: Range<u32>, instances: Range<u32>) { self.draw_raw(vertices, instances); }
    fn draw_indexed(&mut self, indices: Range<u32>, base_vertex: i32, instances: Range<u32>) { self.draw_indexed_raw(indices, base_vertex, instances); }
    fn draw_mesh_tasks(&mut self, _: u32, _: u32, _: u32) { unsupported(self, format_args!("mesh shaders")) }
    fn draw_indirect(&mut self, buf: &DispatchBuffer, offset: wgpu::BufferAddress) { self.draw_indirect_dispatch("draw_indirect", IndirectDrawKind::Draw, buf, offset, 1); }
    fn draw_indexed_indirect(&mut self, buf: &DispatchBuffer, offset: wgpu::BufferAddress) { self.draw_indirect_dispatch("draw_indexed_indirect", IndirectDrawKind::DrawIndexed, buf, offset, 1); }
    fn draw_mesh_tasks_indirect(&mut self, _: &DispatchBuffer, _: wgpu::BufferAddress) { unsupported(self, format_args!("mesh shaders")) }
    fn multi_draw_indirect(&mut self, buf: &DispatchBuffer, offset: wgpu::BufferAddress, count: u32) { self.draw_indirect_dispatch("multi_draw_indirect", IndirectDrawKind::Draw, buf, offset, count); }
    fn multi_draw_indexed_indirect(&mut self, buf: &DispatchBuffer, offset: wgpu::BufferAddress, count: u32) { self.draw_indirect_dispatch("multi_draw_indexed_indirect", IndirectDrawKind::DrawIndexed, buf, offset, count); }
    fn multi_draw_indirect_count(&mut self, _: &DispatchBuffer, _: wgpu::BufferAddress, _: &DispatchBuffer, _: wgpu::BufferAddress, _: u32) { unsupported(self, format_args!("indirect count draws (MULTI_DRAW_INDIRECT_COUNT)")) }
    fn multi_draw_mesh_tasks_indirect(&mut self, _: &DispatchBuffer, _: wgpu::BufferAddress, _: u32) { unsupported(self, format_args!("mesh shaders")) }
    fn multi_draw_indexed_indirect_count(&mut self, _: &DispatchBuffer, _: wgpu::BufferAddress, _: &DispatchBuffer, _: wgpu::BufferAddress, _: u32) { unsupported(self, format_args!("indirect count draws (MULTI_DRAW_INDIRECT_COUNT)")) }
    fn multi_draw_mesh_tasks_indirect_count(&mut self, _: &DispatchBuffer, _: wgpu::BufferAddress, _: &DispatchBuffer, _: wgpu::BufferAddress, _: u32) { unsupported(self, format_args!("mesh shaders")) }
    fn insert_debug_marker(&mut self, _: &str) {}
    fn push_debug_group(&mut self, _: &str) {}
    fn pop_debug_group(&mut self) {}
    fn write_timestamp(&mut self, set: &DispatchQuerySet, query_index: u32) { query::encode_render_pass_timestamp(&self.rec, self.raw.as_deref(), &mut self.keep, set, query_index); }
    fn begin_occlusion_query(&mut self, query_index: u32) { query::begin_occlusion(&self.rec, self.raw.as_deref(), self.occlusion.as_deref_mut(), query_index); }
    fn end_occlusion_query(&mut self) { query::end_occlusion(&self.rec, self.raw.as_deref(), self.occlusion.as_deref_mut()); }
    fn begin_pipeline_statistics_query(&mut self, _: &DispatchQuerySet, _: u32) { unsupported(self, format_args!("query sets")) }
    fn end_pipeline_statistics_query(&mut self) { unsupported(self, format_args!("query sets")) }
    fn execute_bundles(&mut self, bundles: &mut dyn Iterator<Item = &DispatchRenderBundle>) { super::super::bundle::execute_bundles(self, bundles); }
}
