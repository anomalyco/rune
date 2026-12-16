//! Indirect draws: validated per-draw encoding on Metal render passes.

#![allow(unsafe_code)]

use std::sync::Arc;

use objc2_metal::MTLRenderCommandEncoder;

use crate::indirect::{IndirectDrawKind, validate_draw};
use crate::types::{BufferAddress, BufferUsages, ErrorFilter};
use super::super::Shared;
use super::super::store::Store;
use super::MetalPass;

/// Outcome of validating bound pipeline and index-buffer state before a draw call.
#[allow(clippy::box_collection)]
pub(in crate::metal) enum DrawCheck {
    Ready,
    Skip,
    Error(Box<String>),
}

#[cold]
#[inline(never)]
fn draw_check_missing(call_name: &str, what: &str) -> DrawCheck {
    DrawCheck::Error(Box::new(format!("{call_name}: no {what} bound")))
}

/// Validates pipeline (and, when `indexed`, index-buffer) binding state before a draw call.
pub(in crate::metal) fn check_draw_state(
    call_name: &str,
    indexed: bool,
    has_pipeline: bool,
    pipeline_invalid: bool,
    has_index: bool,
    index_invalid: bool,
) -> DrawCheck {
    if pipeline_invalid {
        return DrawCheck::Skip;
    }
    if !has_pipeline {
        return draw_check_missing(call_name, "render pipeline");
    }
    if indexed {
        if index_invalid {
            return DrawCheck::Skip;
        }
        if !has_index {
            return draw_check_missing(call_name, "index buffer");
        }
    }
    DrawCheck::Ready
}

/// Validates indirect-draw device support, buffer ownership, and argument range.
pub(in crate::metal) fn check_indirect_draw(
    shared: &Shared,
    call_name: &str,
    kind: IndirectDrawKind,
    buffer: Option<(BufferUsages, usize, Option<BufferAddress>)>,
    offset: BufferAddress,
    count: u32,
) -> Result<Option<usize>, String> {
    if !shared.supports_indirect {
        return Err(format!(
            "{call_name}: Metal device does not support indirect draw execution"
        ));
    }
    let Some((usage, device_id, buffer_size)) = buffer else {
        return Err(format!(
            "{call_name}: indirect buffer does not belong to Rune's Metal backend"
        ));
    };
    if device_id != shared.device_id() {
        return Err(format!(
            "{call_name}: indirect buffer belongs to a different device"
        ));
    }
    let Some(size) = buffer_size else {
        return Ok(None);
    };
    validate_draw(call_name, kind, usage, offset, count, size).map(Some)
}

impl MetalPass {
    #[allow(clippy::too_many_arguments)]
    pub(in crate::metal) fn draw_indirect_raw(
        &mut self,
        call_name: &str,
        kind: IndirectDrawKind,
        store: &Arc<Store>,
        usage: BufferUsages,
        device_id: usize,
        offset: BufferAddress,
        count: u32,
    ) {
        if self.raw.is_none() {
            return;
        }
        let shared = self.rec.lock().shared_arc();
        let raw = store.current();
        let base = match check_indirect_draw(
            &shared,
            call_name,
            kind,
            Some((usage, device_id, raw.as_ref().map(|r| r.size))),
            offset,
            count,
        ) {
            Ok(Some(base)) => base,
            Ok(None) => return,
            Err(err) => return shared.report(ErrorFilter::Validation, err),
        };
        let Some(raw) = raw else { return };
        match check_draw_state(
            call_name,
            kind == IndirectDrawKind::DrawIndexed,
            self.pipeline.is_some(),
            self.pipeline_invalid,
            self.index.is_some(),
            self.index_invalid,
        ) {
            DrawCheck::Ready => {}
            DrawCheck::Skip => return,
            DrawCheck::Error(err) => return shared.report(ErrorFilter::Validation, *err),
        }
        if count == 0 || self.vertex_invalid != 0 || !self.flush() {
            return;
        }
        let (Some(enc), Some(pipeline)) = (&self.raw, &self.pipeline) else {
            return;
        };
        let stride = kind.stride() as usize;
        match kind {
            IndirectDrawKind::Draw => {
                for i in 0..count as usize {
                    // SAFETY: `validate_draw` verified INDIRECT usage, alignment, and bounds; `raw` is retained in `self.keep`.
                    unsafe {
                        enc.drawPrimitives_indirectBuffer_indirectBufferOffset(
                            pipeline.primitive,
                            &raw.raw,
                            base + i * stride,
                        )
                    };
                }
            }
            IndirectDrawKind::DrawIndexed => {
                let Some((_, ibuf, ioff, ikind, _)) = &self.index else {
                    return;
                };
                let Ok(ioff) = usize::try_from(*ioff) else {
                    return;
                };
                for i in 0..count as usize {
                    // SAFETY: `validate_draw` verified INDIRECT usage, alignment, and bounds; `ibuf` and `raw` stay in `self.keep`.
                    unsafe {
                        enc.drawIndexedPrimitives_indexType_indexBuffer_indexBufferOffset_indirectBuffer_indirectBufferOffset(
                            pipeline.primitive,
                            *ikind,
                            &ibuf.raw,
                            ioff,
                            &raw.raw,
                            base + i * stride,
                        );
                    }
                }
            }
        }
        self.keep.push(raw);
    }
}
