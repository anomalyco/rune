//! Leading overwrite-range coverage tracking and buffer transition recording for DX12.
//!
//! Tracks contiguous `clear_buffer` and `copy_buffer_to_buffer` destination writes that precede
//! any non-overwrite buffer transition on an encoder. Every other buffer transition (including
//! `COPY_DEST` writes from `copy_texture_to_buffer`, `resolve_query_set`, and external
//! `transition_resources` calls) seals coverage fail-closed so later overwrites can never mask
//! an earlier read or partial write. At submit time, `build_lazy_init_preamble` only zeroes
//! uncovered prefix/suffix spans (and skips opening a lazy-init preamble command list on full
//! overwrites covering `0..aligned_size`) while still marking the buffer initialized in
//! `LazyInitShadow`.

use std::sync::atomic::Ordering;

use rune_alloc::SmallBuf;

use crate::dx12::Dx12Error;
use crate::dx12::upload::{Dx12Buffer, UploadRing, zero_buffers_direct};
use crate::win_com::d3d12::{
    D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
    D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATES,
    ID3D12Device, ID3D12GraphicsCommandList,
};

use super::init::LazyInitShadow;
use super::scratch::{RecordedBufferState, RetainedResources};
use super::{
    Dx12CommandEncoder, EncoderRecorder, EncodingEvent, PendingBarrier, clear, combine_buffer_state,
};

/// Recycled `DEFAULT` buffers that still need lazy initialization on this submission, paired with
/// their leading overwrite range and a flag indicating whether any byte remains uncovered.
pub(super) struct PendingBufferInits<'a> {
    pub(super) entries: SmallBuf<(&'a Dx12Buffer, Option<(u64, u64)>), 8>,
    pub(super) needs_zero_copy: bool,
}

/// Returns `(prefix_len, covered_end, suffix_len)` of `0..aligned_size` left uncovered by
/// `covered` (`None` leaves the entire `0..aligned_size` buffer uncovered).
#[inline]
pub(super) fn uncovered_spans(aligned_size: u64, covered: Option<(u64, u64)>) -> (u64, u64, u64) {
    let (start, len) = covered.map_or((0, 0), |(s, e)| (s, e.saturating_sub(s)));
    let prefix = start.min(aligned_size);
    let covered_end = start.saturating_add(len).min(aligned_size);
    (prefix, covered_end, aligned_size.saturating_sub(covered_end))
}

/// Returns `true` when `covered` leaves no uncovered bytes in `0..aligned_size`.
#[inline]
pub(super) fn is_fully_covered(aligned_size: u64, covered: Option<(u64, u64)>) -> bool {
    let (prefix, _, suffix) = uncovered_spans(aligned_size, covered);
    prefix == 0 && suffix == 0
}

/// Merges a non-empty leading overwrite `[offset, offset + len)` into `covered` while
/// `sealed_before_write` is `false`.
///
/// Adjacent and overlapping spans coalesce into one contiguous range. Disjoint spans keep the
/// strictly wider single range (retaining the earlier span on a tie) so unrecorded gaps stay
/// zero-filled in the preamble. Zero-length writes and overflowing ranges (`offset + len >
/// u64::MAX`) are ignored without modifying `covered`.
#[inline]
pub(super) fn merge_leading_overwrite(
    covered: &mut Option<(u64, u64)>,
    sealed_before_write: bool,
    offset: u64,
    len: u64,
) {
    if sealed_before_write || len == 0 {
        return;
    }
    let Some(end) = offset.checked_add(len) else {
        return;
    };
    *covered = match *covered {
        None => Some((offset, end)),
        Some((a, b)) if offset <= b && end >= a => Some((a.min(offset), b.max(end))),
        Some((a, b)) if len > b.saturating_sub(a) => Some((offset, end)),
        existing => existing,
    };
}

/// Collects every recorded buffer that still needs lazy zero-initialization under `shadow` along
/// with its leading overwrite coverage, tracking whether any buffer still has uncovered bytes.
pub(super) fn collect_pending_buffer_inits<'a>(
    initial_buf_states: &'a [RecordedBufferState],
    shadow: &LazyInitShadow,
) -> PendingBufferInits<'a> {
    let mut entries = SmallBuf::new();
    let mut needs_zero_copy = false;
    for rec in initial_buf_states {
        if shadow.buffer_needs_zero(&rec.buffer) {
            if !is_fully_covered(rec.buffer.aligned_size, rec.first_overwrite) {
                needs_zero_copy = true;
            }
            entries.push((&rec.buffer, rec.first_overwrite));
        }
    }
    PendingBufferInits { entries, needs_zero_copy }
}

/// Emits uncovered-range zero-fills for `pending` when `pending.needs_zero_copy` is set.
#[inline]
pub(super) fn zero_pending_buffers(
    device: &ID3D12Device,
    ring: &UploadRing,
    list: &ID3D12GraphicsCommandList,
    pending: &PendingBufferInits<'_>,
    shadow: &mut LazyInitShadow,
    retained: &mut RetainedResources,
) -> Result<u32, Dx12Error> {
    if !pending.needs_zero_copy {
        return Ok(0);
    }
    zero_buffers_direct(device, ring, list, pending.entries.iter().copied(), shadow, retained)
}

impl EncoderRecorder<'_> {
    /// Records a local buffer transition without mutating shared `Dx12Buffer` state, sealing
    /// leading-overwrite tracking fail-closed before any non-overwrite access.
    #[inline]
    pub(super) fn queue_buffer_transition(
        &mut self,
        buffer: &Dx12Buffer,
        target: D3D12_RESOURCE_STATES,
    ) {
        self.queue_buffer_transition_inner(buffer, target, true);
    }

    fn queue_buffer_transition_inner(
        &mut self,
        buffer: &Dx12Buffer,
        target: D3D12_RESOURCE_STATES,
        seal: bool,
    ) {
        if !self.accept_resource_state(target) {
            return;
        }
        if buffer.heap_type != D3D12_HEAP_TYPE_DEFAULT {
            return;
        }
        let id = buffer.identity();
        let scratch = &mut *self.scratch;
        if let Some(rec) = scratch.local_buf_states.get_mut(&id) {
            if seal {
                rec.sealed_before_write = true;
            }
            let prev = rec.final_state;
            let next = combine_buffer_state(prev, target);
            if prev == next {
                if target == D3D12_RESOURCE_STATE_UNORDERED_ACCESS {
                    scratch.pending_barriers.push(PendingBarrier {
                        resource: buffer.resource.clone(),
                        subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        before: target,
                        after: target,
                        is_uav: true,
                    });
                    let _ = self.encoding.step(EncodingEvent::QueueBarrier);
                }
                return;
            }
            rec.final_state = next;
            if clear::coalesce_transition_entry(
                &mut scratch.pending_barriers,
                &buffer.resource,
                D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                prev,
                next,
            ) {
                let _ = self.encoding.step(EncodingEvent::QueueBarrier);
            }
        } else {
            let first = if !self.device.sync.upload_ring.has_staged()
                && !buffer.needs_zero_init.load(Ordering::Acquire)
            {
                buffer.committed_state()
            } else {
                target
            };
            scratch.local_buf_states.insert(
                id,
                RecordedBufferState {
                    buffer: buffer.clone(),
                    first_needed: first,
                    final_state: target,
                    first_overwrite: None,
                    sealed_before_write: seal,
                },
            );
            if first != target {
                clear::coalesce_transition_entry(
                    &mut scratch.pending_barriers,
                    &buffer.resource,
                    D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    first,
                    target,
                );
            }
            let _ = self.encoding.step(EncodingEvent::QueueBarrier);
        }
    }
}

impl Dx12CommandEncoder {
    /// Queues a `COPY_DEST` transition for an unconditional buffer overwrite (`clear_buffer` or
    /// `copy_buffer_to_buffer` destination) without sealing `sealed_before_write`.
    ///
    /// Callers must call [`Self::record_buffer_overwrite`] only after `ensure_list()` succeeds and
    /// the overwriting GPU copy is recorded, so a failed list open never records phantom coverage.
    #[inline]
    pub(super) fn queue_buffer_overwrite_transition(&mut self, buffer: &Dx12Buffer) {
        self.recorder()
            .queue_buffer_transition_inner(buffer, D3D12_RESOURCE_STATE_COPY_DEST, false);
    }

    /// Records a committed `[offset, offset + len)` overwrite on an unsealed `DEFAULT` buffer.
    #[inline]
    pub(super) fn record_buffer_overwrite(&mut self, buffer: &Dx12Buffer, offset: u64, len: u64) {
        if buffer.heap_type != D3D12_HEAP_TYPE_DEFAULT {
            return;
        }
        if let Some(rec) = self.scratch_mut().local_buf_states.get_mut(&buffer.identity()) {
            merge_leading_overwrite(&mut rec.first_overwrite, rec.sealed_before_write, offset, len);
        }
    }
}

#[cfg(test)]
#[path = "buf_init_tests.rs"]
mod tests;
