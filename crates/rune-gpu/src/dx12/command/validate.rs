//! Pure DX12 command, barrier-state, copy, query-write, and render-pass attachment validators.

use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rune_core::FxHashMap;

use crate::dx12::Dx12Error;
use crate::dx12::upload::is_full_subresource_slice;
use crate::types;
use crate::win_com::d3d12::*;

use super::{Dx12QuerySet, Dx12RenderPassDescriptor, clear, pass};

/// D3D12 write states that cannot be OR-combined with any other resource state bit.
pub(crate) const D3D12_EXCLUSIVE_WRITE_STATES: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATES(
    D3D12_RESOURCE_STATE_RENDER_TARGET.0
        | D3D12_RESOURCE_STATE_UNORDERED_ACCESS.0
        | D3D12_RESOURCE_STATE_DEPTH_WRITE.0
        | D3D12_RESOURCE_STATE_COPY_DEST.0
        | D3D12_RESOURCE_STATE_RESOLVE_DEST.0,
);

/// Validates that `state` does not combine any exclusive D3D12 write state with another state bit.
pub(crate) fn validate_resource_state(
    state: D3D12_RESOURCE_STATES,
) -> Result<D3D12_RESOURCE_STATES, Dx12Error> {
    let bits = state.0 as u32;
    if (bits & D3D12_EXCLUSIVE_WRITE_STATES.0 as u32) != 0 && bits.count_ones() > 1 {
        return Err(Dx12Error::InvalidArgument(format!(
            "invalid D3D12 resource state {bits:#x}: exclusive write state cannot be combined with other states"
        )));
    }
    Ok(state)
}

/// Validates that multisampled (`sample_count > 1`) and depth-stencil texture-to-texture copies
/// cover the full source and destination subresource dimensions with zero intra-slice offsets.
pub(crate) fn validate_msaa_and_full_copy(
    sample_count: u32,
    depth_stencil_full: bool,
    src_dim: types::TextureDimension,
    src_ext: types::Extent3d,
    src_origin: types::Origin3d,
    dst_dim: types::TextureDimension,
    dst_ext: types::Extent3d,
    dst_origin: types::Origin3d,
    size: types::Extent3d,
) -> Result<(), Dx12Error> {
    let full = is_full_subresource_slice(src_dim, src_ext, src_origin, size)
        && is_full_subresource_slice(dst_dim, dst_ext, dst_origin, size);
    if sample_count > 1 && !full {
        return Err(Dx12Error::InvalidArgument(
            "copy_texture_to_texture multisampled copy must cover the full subresource with zero offset".into(),
        ));
    }
    if depth_stencil_full && !full {
        return Err(Dx12Error::InvalidArgument(
            "copy_texture_to_texture depth-stencil copy must cover the full subresource".into(),
        ));
    }
    Ok(())
}

/// Rejects staged dirty subrectangles on multisampled (`sample_count > 1`) texture copies.
pub(crate) fn validate_copy_subrects(
    sample_count: u32,
    subrects: &[[u32; 4]],
) -> Result<(), Dx12Error> {
    if sample_count > 1 && !subrects.is_empty() {
        return Err(Dx12Error::InvalidArgument(
            "copy_texture_to_texture multisampled copy does not allow dirty rectangles".into(),
        ));
    }
    Ok(())
}

/// Lock-free committed written-slot bitset shared across clones of a `Dx12QuerySet`.
///
/// Updated only once a command buffer executes in `Dx12Queue::submit` so abandoned encoders and
/// unsubmitted command buffers never mark query slots written.
pub(crate) struct QueryWriteBits {
    words: Box<[AtomicU64]>,
}

impl QueryWriteBits {
    pub(crate) fn new(count: u32) -> Self {
        let len = (count as usize).div_ceil(64);
        Self { words: (0..len).map(|_| AtomicU64::new(0)).collect() }
    }

    #[inline]
    fn id(this: &Arc<Self>) -> usize {
        Arc::as_ptr(this).addr()
    }

    #[inline]
    pub(crate) fn is_committed(&self, index: u32) -> bool {
        let idx = index as usize;
        self.words
            .get(idx / 64)
            .is_some_and(|w| (w.load(Ordering::Acquire) & (1u64 << (idx % 64))) != 0)
    }

    fn commit_mask(&self, mask: &[u64]) {
        for (dst, &bits) in self.words.iter().zip(mask) {
            if bits != 0 {
                dst.fetch_or(bits, Ordering::Release);
            }
        }
    }
}

/// Encoder-local written-slot bitmask staged for one query set until queue submission.
pub(crate) struct RecordedQueryWrites {
    shared: Arc<QueryWriteBits>,
    mask: Vec<u64>,
}

impl RecordedQueryWrites {
    pub(crate) fn commit(&self) {
        self.shared.commit_mask(&self.mask);
    }
}

/// Per-encoder pending query writes merged into shared `QueryWriteBits` upon queue submission.
#[derive(Default)]
pub(crate) struct LocalQueryWrites {
    entries: FxHashMap<usize, RecordedQueryWrites>,
}

impl LocalQueryWrites {
    pub(crate) fn record_write(&mut self, shared: &Arc<QueryWriteBits>, index: u32) {
        let idx = index as usize;
        let entry = self.entries.entry(QueryWriteBits::id(shared)).or_insert_with(|| {
            RecordedQueryWrites { shared: Arc::clone(shared), mask: vec![0; shared.words.len()] }
        });
        if let Some(slot) = entry.mask.get_mut(idx / 64) {
            *slot |= 1u64 << (idx % 64);
        }
    }

    pub(crate) fn validate_written(
        &self,
        shared: &Arc<QueryWriteBits>,
        range: &Range<u32>,
    ) -> Result<(), Dx12Error> {
        let local = self.entries.get(&QueryWriteBits::id(shared)).map(|e| e.mask.as_slice());
        for i in range.clone() {
            let idx = i as usize;
            let in_local = local
                .and_then(|m| m.get(idx / 64))
                .is_some_and(|&w| (w & (1u64 << (idx % 64))) != 0);
            if !in_local && !shared.is_committed(i) {
                return Err(Dx12Error::InvalidArgument(format!(
                    "resolve_query_set cannot resolve unwritten query index {i}"
                )));
            }
        }
        Ok(())
    }

    pub(crate) fn drain_into(&mut self, out: &mut Vec<RecordedQueryWrites>) {
        out.extend(self.entries.drain().map(|(_, v)| v));
    }
}

/// Validates render or compute pass `timestamp_writes`: requires a `Timestamp` query set,
/// in-bounds indices, and distinct beginning/end indices when both are set.
pub(crate) fn validate_pass_timestamps(
    ty: types::QueryType,
    count: u32,
    beginning: Option<u32>,
    end: Option<u32>,
) -> Result<(), Dx12Error> {
    if !matches!(ty, types::QueryType::Timestamp) {
        return Err(Dx12Error::InvalidArgument(
            "timestamp_writes requires a Timestamp query set".into(),
        ));
    }
    if let Some(idx) = beginning {
        pass::validate_timestamp_write(ty, count, idx)?;
    }
    if let Some(idx) = end {
        pass::validate_timestamp_write(ty, count, idx)?;
    }
    if let (Some(b), Some(e)) = (beginning, end)
        && b == e
    {
        return Err(Dx12Error::InvalidArgument(format!(
            "timestamp_writes beginning and end indices must differ (both {b})"
        )));
    }
    Ok(())
}

/// Extracted `(beginning, end)` pass timestamp write targets.
pub(crate) type PassTimestamps<'a> = (Option<(&'a Dx12QuerySet, u32)>, Option<(Dx12QuerySet, u32)>);

/// Validates an optional pass `timestamp_writes` descriptor and returns `(beginning, end)` targets.
pub(crate) fn extract_pass_timestamps<'a>(
    spec: Option<(&'a Dx12QuerySet, Option<u32>, Option<u32>)>,
) -> Result<PassTimestamps<'a>, Dx12Error> {
    let Some((qs, begin, end)) = spec else { return Ok((None, None)) };
    validate_pass_timestamps(qs.ty, qs.count, begin, end)?;
    Ok((begin.map(|i| (qs, i)), end.map(|i| (qs.clone(), i))))
}

/// Runs fallible pass `setup` before invoking `stamp`, so a failed pass setup (such as DSV
/// allocation, lazy-clear preparation, or command-list open) never leaves an unpaired
/// beginning-of-pass timestamp.
pub(crate) fn stage_pass_begin<C, T, E>(
    ctx: &mut C,
    setup: impl FnOnce(&mut C) -> Result<T, E>,
    stamp: impl FnOnce(&mut C) -> Result<(), E>,
) -> Result<T, E> {
    let prepared = setup(ctx)?;
    stamp(ctx)?;
    Ok(prepared)
}

/// Ensures every render-pass color and depth-stencil attachment shares one `sample_count`.
pub(crate) fn validate_attachment_sample_count(
    expected: &mut Option<u32>,
    sample_count: u32,
) -> Result<(), Dx12Error> {
    match *expected {
        Some(prev) if prev != sample_count => Err(Dx12Error::InvalidArgument(format!(
            "render pass attachment sample count mismatch: expected {prev}, got {sample_count}"
        ))),
        _ => {
            *expected = Some(sample_count);
            Ok(())
        }
    }
}

/// Ensures a render-pass MSAA resolve target covers the exact same layer count as its source view.
pub(crate) fn validate_resolve_layer_counts(
    src_layers: u32,
    dst_layers: u32,
) -> Result<(), Dx12Error> {
    if src_layers != dst_layers {
        return Err(Dx12Error::InvalidArgument(format!(
            "resolve target layer count ({dst_layers}) must match color attachment ({src_layers})"
        )));
    }
    Ok(())
}

/// Validates render-pass attachment counts, rejects interior `None` slots after trimming trailing
/// `None` entries, enforces matching sample counts across all attachments, and checks RTV/DSV
/// availability and MSAA resolve target compatibility (including layer counts).
/// Returns the trimmed color-attachment slice length.
pub(crate) fn validate_render_pass_views(
    desc: &Dx12RenderPassDescriptor<'_>,
) -> Result<usize, Dx12Error> {
    if desc.color_attachments.len() > 8 {
        return Err(Dx12Error::InvalidArgument("render pass exceeds 8 color attachments".into()));
    }
    let active_len =
        desc.color_attachments.iter().rposition(Option::is_some).map_or(0, |i| i + 1);
    let mut expected_samples = None;
    for opt_ca in &desc.color_attachments[..active_len] {
        let Some(ca) = opt_ca else {
            return Err(Dx12Error::InvalidArgument(
                "render pass color_attachments contains an interior None slot".into(),
            ));
        };
        if ca.view.rtv().is_none() {
            return Err(Dx12Error::InvalidArgument("color attachment lacks RTV".into()));
        }
        validate_attachment_sample_count(&mut expected_samples, ca.view.texture.sample_count)?;
        if let Some(res) = ca.resolve_target {
            if res.rtv().is_none() {
                return Err(Dx12Error::InvalidArgument("resolve target lacks RTV".into()));
            }
            if ca.view.texture.sample_count <= 1 || res.texture.sample_count != 1 {
                return Err(Dx12Error::InvalidArgument(
                    "resolve requires multisampled color view and single-sampled target".into(),
                ));
            }
            if res.format != ca.view.format {
                return Err(Dx12Error::InvalidArgument("resolve target format mismatch".into()));
            }
            let ca_ext =
                ca.view.texture.size.mip_level_size(ca.view.base_mip, ca.view.texture.dimension);
            let res_ext = res.texture.size.mip_level_size(res.base_mip, res.texture.dimension);
            if (ca_ext.width, ca_ext.height) != (res_ext.width, res_ext.height) {
                return Err(Dx12Error::InvalidArgument(
                    "resolve target dimensions must match color attachment".into(),
                ));
            }
            let src_layers = clear::view_layer_range(ca.view);
            let dst_layers = clear::view_layer_range(res);
            validate_resolve_layer_counts(
                src_layers.end - src_layers.start,
                dst_layers.end - dst_layers.start,
            )?;
        }
    }
    if let Some(ds) = &desc.depth_stencil_attachment {
        if ds.view.dsv().is_none() {
            return Err(Dx12Error::InvalidArgument("depth attachment lacks DSV".into()));
        }
        validate_attachment_sample_count(&mut expected_samples, ds.view.texture.sample_count)?;
    }
    Ok(active_len)
}

/// D3D12 `D3D12_VIEWPORT_BOUNDS_MIN` (inclusive lower bound for `TopLeftX` / `TopLeftY`).
pub(crate) const D3D12_VIEWPORT_BOUNDS_MIN: f32 = -32768.0;
/// D3D12 `D3D12_VIEWPORT_BOUNDS_MAX` (inclusive upper bound for `TopLeftX + Width` / `TopLeftY + Height`).
pub(crate) const D3D12_VIEWPORT_BOUNDS_MAX: f32 = 32767.0;

/// Validates a viewport against D3D12 `RSSetViewports` and WebGPU depth-range rules, preserving
/// negative `x`/`y` origins within `[-32768.0, 32767.0]` for offscreen damage/effect sub-passes.
pub(crate) fn validate_viewport(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    min_depth: f32,
    max_depth: f32,
) -> Result<D3D12_VIEWPORT, Dx12Error> {
    if !(x.is_finite()
        && y.is_finite()
        && w.is_finite()
        && h.is_finite()
        && min_depth.is_finite()
        && max_depth.is_finite())
    {
        return Err(Dx12Error::InvalidArgument("viewport parameters must be finite".into()));
    }
    if w < 0.0 || h < 0.0 {
        return Err(Dx12Error::InvalidArgument(
            "viewport width and height must be non-negative".into(),
        ));
    }
    let right = f64::from(x) + f64::from(w);
    let bottom = f64::from(y) + f64::from(h);
    if x < D3D12_VIEWPORT_BOUNDS_MIN
        || y < D3D12_VIEWPORT_BOUNDS_MIN
        || right > f64::from(D3D12_VIEWPORT_BOUNDS_MAX)
        || bottom > f64::from(D3D12_VIEWPORT_BOUNDS_MAX)
    {
        return Err(Dx12Error::InvalidArgument(
            "viewport rectangle exceeds D3D12 bounds [-32768, 32767]".into(),
        ));
    }
    if !(0.0..=1.0).contains(&min_depth)
        || !(0.0..=1.0).contains(&max_depth)
        || min_depth > max_depth
    {
        return Err(Dx12Error::InvalidArgument(
            "viewport depth bounds must satisfy 0.0 <= min_depth <= max_depth <= 1.0".into(),
        ));
    }
    Ok(D3D12_VIEWPORT {
        TopLeftX: x,
        TopLeftY: y,
        Width: w,
        Height: h,
        MinDepth: min_depth,
        MaxDepth: max_depth,
    })
}

/// Validates device ownership, `INDIRECT` usage, non-`READBACK` heap placement, 4-byte offset
/// alignment, and bounds for an indirect draw or dispatch argument buffer.
pub(crate) fn validate_indirect_buffer(
    buffer: &crate::dx12::upload::Dx12Buffer,
    expected: &Arc<crate::dx12::sync::Dx12SyncState>,
    offset: u64,
    stride: u32,
) -> Result<(), Dx12Error> {
    validate_indirect_range(buffer, expected, offset, u64::from(stride))
}

pub(crate) fn validate_indirect_range(
    buffer: &crate::dx12::upload::Dx12Buffer,
    expected: &Arc<crate::dx12::sync::Dx12SyncState>,
    offset: u64,
    total_bytes: u64,
) -> Result<(), Dx12Error> {
    buffer.check_pass_input(expected, types::BufferUsages::INDIRECT, "indirect", "INDIRECT")?;
    if !offset.is_multiple_of(4) {
        return Err(Dx12Error::InvalidArgument(
            "indirect buffer offset must be 4-byte aligned".into(),
        ));
    }
    if offset.checked_add(total_bytes).is_none_or(|end| end > buffer.size()) {
        return Err(Dx12Error::InvalidArgument("indirect arguments exceed buffer size".into()));
    }
    Ok(())
}
