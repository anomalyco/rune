//! Indirect draws: the validated, per-draw encoding and the wgpu-facing buffer dispatch.

#![allow(unsafe_code)]

use std::sync::Arc;

use objc2_metal::MTLRenderCommandEncoder;
use wgpu::custom::DispatchBuffer;

use crate::indirect::IndirectDrawKind;
use super::super::bundle::{DrawCheck, check_draw_state, check_indirect_draw};
use super::super::resource::MetalBuffer;
use super::super::store::Store;
use super::MetalPass;

impl MetalPass {
    #[allow(clippy::too_many_arguments)]
    pub(in crate::metal) fn draw_indirect_raw(
        &mut self, call_name: &str, kind: IndirectDrawKind, store: &Arc<Store>,
        usage: wgpu::BufferUsages, device_id: usize, offset: wgpu::BufferAddress, count: u32,
    ) {
        if self.raw.is_none() { return }
        let shared = self.rec.lock().shared_arc();
        let raw = store.current();
        let base = match check_indirect_draw(&shared, call_name, kind, Some((usage, device_id, raw.as_ref().map(|r| r.size))), offset, count) {
            Ok(Some(base)) => base,
            Ok(None) => return,
            Err(err) => return shared.report(wgpu::ErrorFilter::Validation, err),
        };
        let Some(raw) = raw else { return };
        match check_draw_state(call_name, kind == IndirectDrawKind::DrawIndexed, self.pipeline.is_some(), self.pipeline_invalid, self.index.is_some(), self.index_invalid) {
            DrawCheck::Ready => {}
            DrawCheck::Skip => return,
            DrawCheck::Error(err) => return shared.report(wgpu::ErrorFilter::Validation, *err),
        }
        if count == 0 || self.vertex_invalid != 0 || !self.flush() { return }
        let (Some(enc), Some(pipeline)) = (&self.raw, &self.pipeline) else { return };
        let stride = kind.stride() as usize;
        match kind {
            IndirectDrawKind::Draw => for i in 0..count as usize {
                // SAFETY: `validate_draw` verified `BufferUsages::INDIRECT`, 4-byte alignment, and
                // `base + count * 16 <= raw.size <= usize::MAX`; `raw` is retained in `self.keep`.
                unsafe { enc.drawPrimitives_indirectBuffer_indirectBufferOffset(pipeline.primitive, &raw.raw, base + i * stride) };
            },
            IndirectDrawKind::DrawIndexed => {
                let Some((_, ibuf, ioff, ikind, _)) = &self.index else { return };
                let Ok(ioff) = usize::try_from(*ioff) else { return };
                for i in 0..count as usize {
                    // SAFETY: `validate_draw` verified `BufferUsages::INDIRECT`, 4-byte alignment, and
                    // `base + count * 20 <= raw.size <= usize::MAX`; `ibuf` and `raw` stay in `self.keep`.
                    unsafe {
                        enc.drawIndexedPrimitives_indexType_indexBuffer_indexBufferOffset_indirectBuffer_indirectBufferOffset(
                            pipeline.primitive, *ikind, &ibuf.raw, ioff, &raw.raw, base + i * stride,
                        );
                    }
                }
            }
        }
        self.keep.push(raw);
    }

    pub(super) fn draw_indirect_dispatch(&mut self, call_name: &str, kind: IndirectDrawKind, buffer: &DispatchBuffer, offset: wgpu::BufferAddress, count: u32) {
        if self.raw.is_none() { return }
        let Some(mb) = buffer.as_custom::<MetalBuffer>() else { return self.report_foreign(call_name, "indirect buffer") };
        self.draw_indirect_raw(call_name, kind, &mb.store, mb.usage, mb.shared.device_id(), offset, count);
    }
}
