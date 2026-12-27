//! Indirect draws: validated per-draw encoding on Metal render passes.

#![allow(unsafe_code)]

use std::ops::Range;
use std::sync::Arc;

use crate::indirect::{
    IndirectDrawKind, VERTEX_BUFFER_ALIGNMENT, validate_draw, validate_index_buffer,
    validate_indirect_index_slice, validate_vertex_buffer,
};
use crate::types::{BufferAddress, BufferUsages, ErrorFilter, IndexFormat};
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

/// Validates that every vertex buffer slot in `required` is present in `bound`.
pub(in crate::metal) fn check_vertex_slots(
    call_name: &str,
    required: u32,
    bound: u32,
) -> Result<(), String> {
    let missing = required & !bound;
    if missing == 0 {
        Ok(())
    } else {
        Err(format!(
            "{call_name}: vertex buffer slot {} must be bound before draw",
            missing.trailing_zeros()
        ))
    }
}

/// Validates that `indices` fits within the bound index-buffer slice and backing buffer, returning
/// the byte offset of `indices.start` relative to the bound slice.
pub(in crate::metal) fn check_index_range(
    indices: &Range<u32>,
    offset: BufferAddress,
    size: BufferAddress,
    stride: BufferAddress,
    buffer_size: BufferAddress,
) -> Result<BufferAddress, String> {
    let byte_start = u64::from(indices.start).saturating_mul(stride);
    let byte_end = u64::from(indices.end).saturating_mul(stride);
    if byte_end > size || offset.checked_add(byte_end).is_none_or(|end| end > buffer_size) {
        return Err(format!(
            "RenderPass::draw_indexed: range {}..{} exceeds bound index buffer limit of {} indices",
            indices.start, indices.end, size / stride,
        ));
    }
    Ok(byte_start)
}

/// Validates that a vertex buffer includes [`BufferUsages::VERTEX`].
pub(in crate::metal) fn check_vertex_usage(usage: BufferUsages) -> Result<(), String> {
    if usage.contains(BufferUsages::VERTEX) {
        Ok(())
    } else {
        Err("RenderPass::set_vertex_buffer buffer is missing BufferUsages::VERTEX".into())
    }
}

/// Validates vertex-buffer device ownership, `VERTEX` usage, 4-byte alignment, and slice bounds.
pub(in crate::metal) fn check_vertex_buffer(
    pass_device_id: usize,
    usage: BufferUsages,
    device_id: usize,
    offset: BufferAddress,
    size: BufferAddress,
    buffer_size: Option<BufferAddress>,
) -> Result<Option<usize>, String> {
    if device_id != pass_device_id {
        return Err(
            "RenderPass::set_vertex_buffer: vertex buffer belongs to a different device".into(),
        );
    }
    let Some(buf_size) = buffer_size else {
        check_vertex_usage(usage)?;
        if !offset.is_multiple_of(VERTEX_BUFFER_ALIGNMENT) {
            return Err(format!(
                "RenderPass::set_vertex_buffer offset {offset} must be a multiple of {VERTEX_BUFFER_ALIGNMENT} bytes"
            ));
        }
        return Ok(None);
    };
    validate_vertex_buffer("RenderPass::set_vertex_buffer", usage, offset, size, buf_size).map(Some)
}

/// Validates index-buffer device ownership, `INDEX` usage, alignment, and slice range.
pub(in crate::metal) fn check_index_buffer(
    shared: &Shared,
    usage: BufferUsages,
    device_id: usize,
    format: IndexFormat,
    offset: BufferAddress,
    size: BufferAddress,
    buffer_size: Option<BufferAddress>,
) -> Result<Option<BufferAddress>, String> {
    if device_id != shared.device_id() {
        return Err("RenderPass::set_index_buffer: index buffer belongs to a different device".into());
    }
    let Some(buf_size) = buffer_size else {
        if !usage.contains(BufferUsages::INDEX) {
            return Err("RenderPass::set_index_buffer buffer is missing BufferUsages::INDEX".into());
        }
        let stride = u64::from(format.byte_size());
        if !offset.is_multiple_of(stride) {
            return Err(format!(
                "RenderPass::set_index_buffer offset {offset} must be a multiple of {stride} bytes for {format:?}"
            ));
        }
        return Ok(None);
    };
    validate_index_buffer("RenderPass::set_index_buffer", usage, format, offset, size, buf_size)
        .map(|(_, stride)| Some(stride))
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
        if !self.graphics_clean || kind != IndirectDrawKind::Draw {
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
        }
        if count == 0 || !self.ensure_draw_ready(call_name) {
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
                        enc.draw_primitives_indirect(
                            pipeline.primitive,
                            &raw.raw,
                            base + i * stride,
                        )
                    };
                }
            }
            IndirectDrawKind::DrawIndexed => {
                let Some((_, ibuf, ioff, ilen, ikind, istride)) = &self.index else {
                    return;
                };
                let ioff = match validate_indirect_index_slice(
                    call_name, *ioff, *ilen, *istride, ibuf.size,
                ) {
                    Ok(ioff) => ioff,
                    Err(err) => return shared.report(ErrorFilter::Validation, err),
                };
                for i in 0..count as usize {
                    // SAFETY: `validate_draw` verified INDIRECT usage, 4-byte alignment, and bounds;
                    // `set_index_buffer_raw` verified INDEX usage and same-device ownership; and
                    // `validate_indirect_index_slice` verified `ioff` is `*istride`-aligned with at
                    // least one in-bounds index inside `ibuf`. Both `ibuf` and `raw` stay in `self.keep`.
                    unsafe {
                        enc.draw_indexed_primitives_indirect(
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

#[cfg(test)]
mod tests {
    use crate::types::BufferUsages;

    use super::{check_vertex_buffer, check_vertex_slots, check_vertex_usage};

    #[test]
    fn rejects_unrebound_required_vertex_slot() {
        let required = (1u32 << 0) | (1u32 << 2);
        assert!(check_vertex_slots("RenderPass::draw", required, required).is_ok());
        assert!(check_vertex_slots("RenderPass::draw", 0, 0).is_ok());
        assert!(check_vertex_slots("RenderPass::draw", required, 0).is_err());
        let err = check_vertex_slots("RenderPass::draw", required, 1u32 << 0).unwrap_err();
        assert!(err.contains("slot 2"), "{err}");
        assert!(check_vertex_slots("RenderPass::draw", 1u32 << 8, u32::from(u8::MAX)).is_err());
        assert!(check_vertex_usage(BufferUsages::VERTEX).is_ok());
        assert!(check_vertex_usage(BufferUsages::VERTEX | BufferUsages::COPY_DST).is_ok());
        assert!(check_vertex_usage(BufferUsages::STORAGE).is_err());
        assert_eq!(check_vertex_buffer(1, BufferUsages::VERTEX, 1, 4, 12, Some(16)), Ok(Some(4)));
        assert_eq!(check_vertex_buffer(1, BufferUsages::VERTEX, 1, 4, 12, None), Ok(None));
        assert!(check_vertex_buffer(1, BufferUsages::VERTEX, 2, 0, 16, Some(16)).is_err());
        assert!(check_vertex_buffer(1, BufferUsages::VERTEX, 1, 1, 15, Some(16)).is_err());
        assert!(check_vertex_buffer(1, BufferUsages::VERTEX, 1, 1, 15, None).is_err());
        assert!(check_vertex_buffer(1, BufferUsages::VERTEX, 1, 8, 12, Some(16)).is_err());
    }
}
