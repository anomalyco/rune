//! Lock-free per-buffer GPU access tracking and pre-transfer WAR/WAW barrier planning for Vulkan.
//!
//! Kept free of `rune-vk-ffi` types so the atomic publication protocol, record-time barrier
//! coalescing, and submit-time submission-order reconciliation compile and unit-test on every host
//! target without a Vulkan loader.

#![forbid(unsafe_code)]
#![cfg_attr(not(any(target_os = "linux", target_os = "android")), allow(dead_code))]

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

use rune_alloc::SmallBuf;
use rune_core::FxHashMap;

use crate::types::ShaderStages;

/// Total number of tracked access/stage flag bits (`0..ACCESS_BIT_COUNT`).
pub(crate) const ACCESS_BIT_COUNT: usize = 8;

/// Inline capacity for per-submit pre-transfer barrier plans and batch-local buffer maps.
pub(crate) const INLINE_BATCH_BUFFERS: usize = 8;

/// No recorded buffer access.
pub(crate) const ACCESS_NONE: u32 = 0;
/// Indirect draw/dispatch command buffer read (`VK_PIPELINE_STAGE_DRAW_INDIRECT_BIT`).
pub(crate) const ACCESS_DRAW_INDIRECT: u32 = 1 << 0;
/// Vertex or index buffer read (`VK_PIPELINE_STAGE_VERTEX_INPUT_BIT`).
pub(crate) const ACCESS_VERTEX_INPUT: u32 = 1 << 1;
/// Vertex shader buffer access (`VK_PIPELINE_STAGE_VERTEX_SHADER_BIT`).
pub(crate) const ACCESS_VERTEX_SHADER: u32 = 1 << 2;
/// Fragment shader buffer access (`VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT`).
pub(crate) const ACCESS_FRAGMENT_SHADER: u32 = 1 << 3;
/// Compute shader buffer access (`VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT`).
pub(crate) const ACCESS_COMPUTE_SHADER: u32 = 1 << 4;
/// Transfer-stage buffer read or write (`VK_PIPELINE_STAGE_TRANSFER_BIT`).
pub(crate) const ACCESS_TRANSFER: u32 = 1 << 5;
/// Writable storage-buffer access (`VK_ACCESS_SHADER_WRITE_BIT`).
pub(crate) const ACCESS_SHADER_WRITE: u32 = 1 << 6;
/// Transfer write access (`VK_ACCESS_TRANSFER_WRITE_BIT`).
pub(crate) const ACCESS_TRANSFER_WRITE: u32 = 1 << 7;

/// All tracked pipeline-stage bits (excludes write-access qualifier bits).
pub(crate) const ACCESS_STAGE_MASK: u32 = ACCESS_DRAW_INDIRECT
    | ACCESS_VERTEX_INPUT
    | ACCESS_VERTEX_SHADER
    | ACCESS_FRAGMENT_SHADER
    | ACCESS_COMPUTE_SHADER
    | ACCESS_TRANSFER;

/// Shader pipeline-stage bits that support `VK_ACCESS_SHADER_WRITE_BIT`.
pub(crate) const ACCESS_SHADER_STAGE_MASK: u32 =
    ACCESS_VERTEX_SHADER | ACCESS_FRAGMENT_SHADER | ACCESS_COMPUTE_SHADER;

/// Write-access qualifier bits requiring a `VkMemoryBarrier` before a transfer write.
pub(crate) const ACCESS_WRITE_MASK: u32 = ACCESS_SHADER_WRITE | ACCESS_TRANSFER_WRITE;

/// Converts a bind-group buffer entry's shader visibility and writability into an access bitmask.
#[inline]
#[must_use]
pub(crate) fn binding_buffer_access(visibility: ShaderStages, writable: bool) -> u8 {
    let mut bits = 0u8;
    if visibility.contains(ShaderStages::VERTEX) {
        bits |= ACCESS_VERTEX_SHADER as u8;
    }
    if visibility.contains(ShaderStages::FRAGMENT) {
        bits |= ACCESS_FRAGMENT_SHADER as u8;
    }
    if visibility.contains(ShaderStages::COMPUTE) {
        bits |= ACCESS_COMPUTE_SHADER as u8;
    }
    if writable && bits != 0 {
        bits |= ACCESS_SHADER_WRITE as u8;
    }
    bits
}

/// Filters a stored bind-group buffer access mask to the stages active in a graphics or compute
/// pass, dropping `ACCESS_SHADER_WRITE` when none of the pass's stages match `visibility`.
#[inline]
#[must_use]
pub(crate) const fn filter_shader_access(bits: u8, is_compute: bool) -> u32 {
    let raw = bits as u32;
    let stage_mask = if is_compute {
        ACCESS_COMPUTE_SHADER
    } else {
        ACCESS_VERTEX_SHADER | ACCESS_FRAGMENT_SHADER
    };
    let stages = raw & stage_mask;
    if stages == 0 {
        ACCESS_NONE
    } else {
        stages | (raw & ACCESS_SHADER_WRITE)
    }
}

#[inline]
#[must_use]
const fn required_read_write_stages(bits: u32) -> (u32, u32) {
    let read_stages = bits & ACCESS_STAGE_MASK;
    let mut write_stages = ACCESS_NONE;
    if (bits & ACCESS_SHADER_WRITE) != 0 {
        write_stages |= read_stages & ACCESS_SHADER_STAGE_MASK;
    }
    if (bits & ACCESS_TRANSFER_WRITE) != 0 {
        write_stages |= ACCESS_TRANSFER;
    }
    (read_stages, write_stages)
}

#[inline]
#[must_use]
const fn writes_for_stages(write_stages: u32) -> u32 {
    let mut writes = ACCESS_NONE;
    if (write_stages & ACCESS_SHADER_STAGE_MASK) != 0 {
        writes |= ACCESS_SHADER_WRITE;
    }
    if (write_stages & ACCESS_TRANSFER) != 0 {
        writes |= ACCESS_TRANSFER_WRITE;
    }
    writes
}

/// Lock-free per-buffer GPU access state for pre-transfer WAR/WAW hazard queries.
///
/// Each of the [`ACCESS_BIT_COUNT`] bits tracks:
/// - `unsubmitted`: number of live, unsubmitted encoders/command buffers that recorded that bit.
/// - `submitted_serial`: highest queue serial where a committed submission recorded that bit.
///
/// # Ordering invariant
/// [`commit_submit`](Self::commit_submit) stamps `submitted_serial` (`AcqRel`) strictly *before*
/// decrementing `unsubmitted` (`AcqRel`). [`active_bits`](Self::active_bits) loads `unsubmitted`
/// (`Acquire`) strictly *before* `submitted_serial` (`Acquire`), so a concurrent encoder can never
/// observe the decremented `unsubmitted` count without also observing the stamped serial.
#[derive(Default)]
pub(crate) struct BufferAccessState {
    unsubmitted: [AtomicU32; ACCESS_BIT_COUNT],
    submitted_serial: [AtomicU64; ACCESS_BIT_COUNT],
}

impl AsRef<Self> for BufferAccessState {
    #[inline]
    fn as_ref(&self) -> &Self {
        self
    }
}

impl BufferAccessState {
    /// Records that one live encoder added every set bit in `bits` for the first time.
    #[inline]
    pub(crate) fn record_unsubmitted(&self, bits: u32) {
        let mut rem = bits & (ACCESS_STAGE_MASK | ACCESS_WRITE_MASK);
        while rem != 0 {
            let idx = rem.trailing_zeros() as usize;
            self.unsubmitted[idx].fetch_add(1, Ordering::AcqRel);
            rem &= rem - 1;
        }
    }

    /// Commits a previously recorded encoder's `bits` at queue submission `serial`.
    ///
    /// Must run on successful `vkQueueSubmit` before `serial` can be observed in
    /// `last_completed_serial()`. Performs zero locks or drops.
    #[inline]
    pub(crate) fn commit_submit(&self, serial: u64, bits: u32) {
        let mut rem = bits & (ACCESS_STAGE_MASK | ACCESS_WRITE_MASK);
        while rem != 0 {
            let idx = rem.trailing_zeros() as usize;
            if self.submitted_serial[idx].load(Ordering::Relaxed) < serial {
                self.submitted_serial[idx].fetch_max(serial, Ordering::AcqRel);
            }
            let prev = self.unsubmitted[idx].fetch_sub(1, Ordering::AcqRel);
            debug_assert!(prev > 0, "unsubmitted buffer access count underflowed on commit");
            rem &= rem - 1;
        }
    }

    /// Releases a previously recorded encoder's `bits` when abandoned or dropped without submit.
    #[inline]
    pub(crate) fn cancel_unsubmitted(&self, bits: u32) {
        let mut rem = bits & (ACCESS_STAGE_MASK | ACCESS_WRITE_MASK);
        while rem != 0 {
            let idx = rem.trailing_zeros() as usize;
            let prev = self.unsubmitted[idx].fetch_sub(1, Ordering::AcqRel);
            debug_assert!(prev > 0, "unsubmitted buffer access count underflowed on cancel");
            rem &= rem - 1;
        }
    }

    /// Returns the union of access bits still in flight (`submitted_serial > completed`) or held
    /// by another unsubmitted encoder.
    ///
    /// Bits set in `self_skip` discount `1` from `unsubmitted[bit]` for the calling encoder's own
    /// disjoint `PendingTransferBatch` (already serialized against overlaps by
    /// `PendingTransferBatch::needs_flush_before`).
    #[inline]
    #[must_use]
    pub(crate) fn active_bits(&self, completed: u64, self_skip: u32) -> u32 {
        let mut active = ACCESS_NONE;
        for idx in 0..ACCESS_BIT_COUNT {
            let mask = 1u32 << idx;
            let threshold = u32::from((self_skip & mask) != 0);
            if self.unsubmitted[idx].load(Ordering::Acquire) > threshold
                || self.submitted_serial[idx].load(Ordering::Acquire) > completed
            {
                active |= mask;
            }
        }
        active
    }

    /// Returns the union of access bits whose highest committed submission serial exceeds
    /// `completed`, ignoring unsubmitted encoders.
    ///
    /// Used under `submit_lock` to reconcile out-of-order cross-submit hazards without blocking on
    /// unrelated future encoders.
    #[inline]
    #[must_use]
    pub(crate) fn submitted_bits_after(&self, completed: u64) -> u32 {
        let mut active = ACCESS_NONE;
        for idx in 0..ACCESS_BIT_COUNT {
            if self.submitted_serial[idx].load(Ordering::Acquire) > completed {
                active |= 1u32 << idx;
            }
        }
        active
    }
}

/// Planned global `vkCmdPipelineBarrier` targeting `VK_PIPELINE_STAGE_TRANSFER_BIT`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PreTransferBarrier {
    /// Non-zero subset of [`ACCESS_STAGE_MASK`] for `srcStageMask`.
    pub(crate) src_stages: u32,
    /// Subset of [`ACCESS_WRITE_MASK`] for `VkMemoryBarrier::srcAccessMask` (`0` = execution-only).
    pub(crate) src_writes: u32,
}

/// Per-encoder coalescing tracker for pre-transfer WAR/WAW barriers.
///
/// Tracks two coverage pairs:
/// - `covered_{read,write}_stages`: stages synchronized since the last pass end, raw command, or
///   non-batched transfer read (cleared on [`reset`](Self::reset) to protect intra-encoder work).
/// - `entry_covered_{read,write}_stages`: monotonic union of stages synchronized anywhere earlier
///   in this encoder (never cleared by [`reset`](Self::reset)), recording what the encoder already
///   guarantees against prior command buffers when reordered at submit time.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PreTransferTracker {
    covered_read_stages: u32,
    covered_write_stages: u32,
    entry_covered_read_stages: u32,
    entry_covered_write_stages: u32,
    batch_gen: u64,
    #[cfg(test)]
    pub(crate) emitted: u32,
}

impl Default for PreTransferTracker {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl PreTransferTracker {
    /// Creates an empty tracker at the start of a command encoder.
    #[inline]
    #[must_use]
    pub(crate) const fn new() -> Self {
        Self {
            covered_read_stages: ACCESS_NONE,
            covered_write_stages: ACCESS_NONE,
            entry_covered_read_stages: ACCESS_NONE,
            entry_covered_write_stages: ACCESS_NONE,
            batch_gen: 1,
            #[cfg(test)]
            emitted: 0,
        }
    }

    /// Current generation tagging accesses recorded solely inside the open `PendingTransferBatch`.
    #[inline]
    #[must_use]
    pub(crate) const fn batch_gen(&self) -> u64 {
        self.batch_gen
    }

    /// Monotonic `(covered_reads, covered_writes)` stage coverage already emitted inside this
    /// encoder against any command buffer submitted ahead of it.
    #[inline]
    #[must_use]
    pub(crate) const fn entry_coverage(&self) -> (u8, u8) {
        (self.entry_covered_read_stages as u8, self.entry_covered_write_stages as u8)
    }

    /// Clears intra-encoder coverage after a pass ends, a raw command executes, or the encoder is
    /// discarded, and advances the batch generation.
    #[inline]
    pub(crate) fn reset(&mut self) {
        self.covered_read_stages = ACCESS_NONE;
        self.covered_write_stages = ACCESS_NONE;
        self.batch_gen = self.batch_gen.wrapping_add(1).max(1);
    }

    /// Records that a trailing `TRANSFER -> ALL_COMMANDS | HOST` barrier (making `TRANSFER_WRITE`
    /// available to `MEMORY_READ | MEMORY_WRITE | HOST_READ`) just ran, closing the pending batch.
    #[inline]
    pub(crate) fn on_transfer_write_barrier(&mut self) {
        self.covered_read_stages |= ACCESS_TRANSFER;
        self.covered_write_stages |= ACCESS_TRANSFER;
        self.entry_covered_read_stages |= ACCESS_TRANSFER;
        self.entry_covered_write_stages |= ACCESS_TRANSFER;
        self.batch_gen = self.batch_gen.wrapping_add(1).max(1);
    }

    /// Invalidates intra-encoder `TRANSFER` coverage after a buffer read executed outside
    /// `PendingTransferBatch` (such as `copy_buffer_to_texture`) with no subsequent
    /// transfer-to-transfer barrier.
    #[inline]
    pub(crate) fn on_transfer_read(&mut self) {
        self.covered_read_stages &= !ACCESS_TRANSFER;
        self.covered_write_stages &= !ACCESS_TRANSFER;
    }

    /// Returns the minimal barrier needed before a transfer write to a buffer with `needed` active
    /// access bits, or `None` when every required stage and write is already covered.
    #[must_use]
    pub(crate) fn plan_barrier(&mut self, needed: u32) -> Option<PreTransferBarrier> {
        let (needed_reads, needed_writes) = required_read_write_stages(needed);
        let missing_reads = needed_reads & !self.covered_read_stages;
        let missing_writes = needed_writes & !self.covered_write_stages;
        if missing_reads == 0 && missing_writes == 0 {
            return None;
        }
        let src_stages = missing_reads | missing_writes;
        let src_writes = writes_for_stages(missing_writes);
        self.covered_read_stages |= src_stages;
        self.entry_covered_read_stages |= src_stages;
        if (src_writes & ACCESS_SHADER_WRITE) != 0 {
            let shader = src_stages & ACCESS_SHADER_STAGE_MASK;
            self.covered_write_stages |= shader;
            self.entry_covered_write_stages |= shader;
        }
        if (src_writes & ACCESS_TRANSFER_WRITE) != 0 {
            let transfer = src_stages & ACCESS_TRANSFER;
            self.covered_write_stages |= transfer;
            self.entry_covered_write_stages |= transfer;
        }
        #[cfg(test)]
        {
            self.emitted = self.emitted.saturating_add(1);
        }
        Some(PreTransferBarrier { src_stages, src_writes })
    }
}

/// Pure-Rust per-encoder entry tracking which access bits an encoder added to one buffer, whether
/// each bit belongs solely to the currently open `PendingTransferBatch`, and the monotonic entry
/// coverage present before the buffer's first transfer write in that encoder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct LocalAccessRecord {
    bits: u8,
    batch_only: u8,
    first_write_coverage: Option<(u8, u8)>,
    batch_gen: u64,
}

impl LocalAccessRecord {
    /// Creates a record after `bits` are first added to a buffer on an encoder.
    #[inline]
    #[must_use]
    pub(crate) fn new(state: &BufferAccessState, bits: u8, in_batch: bool, batch_gen: u64) -> Self {
        if bits != 0 {
            state.record_unsubmitted(u32::from(bits));
        }
        Self {
            bits,
            batch_only: if in_batch { bits } else { 0 },
            first_write_coverage: None,
            batch_gen: if in_batch { batch_gen } else { 0 },
        }
    }

    /// Merges newly recorded `bits` into the record, incrementing `state` only for bits not yet
    /// recorded by this encoder.
    #[inline]
    pub(crate) fn record(
        &mut self,
        state: &BufferAccessState,
        bits: u8,
        in_batch: bool,
        batch_gen: u64,
    ) {
        let added = bits & !self.bits;
        if added != 0 {
            state.record_unsubmitted(u32::from(added));
            self.bits |= added;
        }
        if in_batch {
            if self.batch_gen != batch_gen {
                self.batch_gen = batch_gen;
                self.batch_only = 0;
            }
            self.batch_only |= added;
        } else if self.batch_gen == batch_gen {
            self.batch_only &= !bits;
        }
    }

    /// Latches the monotonic entry coverage present immediately before the buffer's first transfer
    /// write in this encoder (subsequent writes keep the earlier, minimal coverage).
    #[inline]
    pub(crate) const fn record_first_write_coverage(&mut self, coverage: (u8, u8)) {
        if self.first_write_coverage.is_none() {
            self.first_write_coverage = Some(coverage);
        }
    }

    /// Returns the currently uncommitted access bitmask recorded by this encoder.
    #[inline]
    #[must_use]
    pub(crate) const fn bits(&self) -> u8 {
        self.bits
    }

    /// Returns the entry coverage captured at this buffer's first transfer write, if any.
    #[inline]
    #[must_use]
    pub(crate) const fn first_write_coverage(&self) -> Option<(u8, u8)> {
        self.first_write_coverage
    }

    /// Returns the bitmask of `unsubmitted` counts owned strictly by the active transfer batch.
    #[inline]
    #[must_use]
    pub(crate) const fn self_skip(&self, batch_gen: u64) -> u32 {
        if self.batch_gen == batch_gen {
            self.batch_only as u32
        } else {
            ACCESS_NONE
        }
    }

    /// Commits any uncommitted bits at `serial`, leaving the record cleared without dropping.
    #[inline]
    pub(crate) fn commit(&mut self, state: &BufferAccessState, serial: u64) {
        let bits = core::mem::replace(&mut self.bits, 0);
        if bits != 0 {
            state.commit_submit(serial, u32::from(bits));
        }
    }

    /// Cancels any uncommitted bits when the encoder/command buffer is dropped without submit.
    #[inline]
    pub(crate) fn cancel(&mut self, state: &BufferAccessState) {
        let bits = core::mem::replace(&mut self.bits, 0);
        if bits != 0 {
            state.cancel_unsubmitted(u32::from(bits));
        }
    }
}

/// Per-encoder RAII guard holding one buffer's unsubmitted access bit counts until committed on
/// successful submission or canceled on drop/discard (never drops `Arc` during `commit`).
pub(crate) struct AccessGuard<T: AsRef<BufferAccessState>> {
    owner: Arc<T>,
    record: LocalAccessRecord,
}

impl<T: AsRef<BufferAccessState>> AccessGuard<T> {
    #[inline]
    #[must_use]
    pub(crate) fn new(owner: Arc<T>, bits: u8, in_batch: bool, batch_gen: u64) -> Self {
        let record = LocalAccessRecord::new(owner.as_ref().as_ref(), bits, in_batch, batch_gen);
        Self { owner, record }
    }

    #[inline]
    #[must_use]
    pub(crate) fn owner(&self) -> &T {
        &self.owner
    }

    #[inline]
    pub(crate) fn record(&mut self, bits: u8, in_batch: bool, batch_gen: u64) {
        self.record.record(self.owner.as_ref().as_ref(), bits, in_batch, batch_gen);
    }

    #[inline]
    pub(crate) const fn record_first_write_coverage(&mut self, coverage: (u8, u8)) {
        self.record.record_first_write_coverage(coverage);
    }

    #[inline]
    #[must_use]
    pub(crate) const fn bits(&self) -> u8 {
        self.record.bits()
    }

    #[inline]
    #[must_use]
    pub(crate) const fn first_write_coverage(&self) -> Option<(u8, u8)> {
        self.record.first_write_coverage()
    }

    #[inline]
    #[must_use]
    pub(crate) const fn self_skip(&self, batch_gen: u64) -> u32 {
        self.record.self_skip(batch_gen)
    }

    #[inline]
    pub(crate) fn commit(&mut self, serial: u64) {
        self.record.commit(self.owner.as_ref().as_ref(), serial);
    }
}

impl<T: AsRef<BufferAccessState>> Drop for AccessGuard<T> {
    fn drop(&mut self) {
        self.record.cancel(self.owner.as_ref().as_ref());
    }
}

/// Submit-time snapshot of one buffer's first transfer write inside a command buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PreTransferCheck {
    /// Stable buffer identity key (matches the key passed in `accesses_of`).
    pub(crate) key: usize,
    /// Read/execution stage bits already covered before the buffer's first write in the CB.
    pub(crate) covered_reads: u8,
    /// Write stage bits already covered before the buffer's first write in the CB.
    pub(crate) covered_writes: u8,
    /// Committed prior submission access bits whose serial still exceeds `completed`.
    pub(crate) submitted_bits: u8,
}

enum EarlierAccess {
    Inline(SmallBuf<(usize, u8), INLINE_BATCH_BUFFERS>),
    Heap(FxHashMap<usize, u8>),
}

impl EarlierAccess {
    #[inline]
    const fn new() -> Self {
        Self::Inline(SmallBuf::new())
    }

    #[inline]
    fn get(&self, key: usize) -> u8 {
        match self {
            Self::Inline(entries) => entries.iter().find_map(|&(k, v)| (k == key).then_some(v)).unwrap_or(0),
            Self::Heap(map) => map.get(&key).copied().unwrap_or(0),
        }
    }

    #[inline]
    fn or_insert(&mut self, key: usize, bits: u8) {
        if bits == 0 {
            return;
        }
        match self {
            Self::Inline(entries) => {
                if let Some(entry) = entries.iter_mut().find(|e| e.0 == key) {
                    entry.1 |= bits;
                    return;
                }
                if entries.len() < INLINE_BATCH_BUFFERS {
                    entries.push((key, bits));
                    return;
                }
            }
            Self::Heap(map) => {
                *map.entry(key).or_insert(0) |= bits;
                return;
            }
        }
        self.spill(key, bits);
    }

    #[cold]
    #[inline(never)]
    fn spill(&mut self, key: usize, bits: u8) {
        let Self::Inline(entries) = self else {
            return;
        };
        let mut map = FxHashMap::default();
        map.reserve(entries.len() + 1);
        for &(k, v) in entries.iter() {
            map.insert(k, v);
        }
        *map.entry(key).or_insert(0) |= bits;
        *self = Self::Heap(map);
    }
}

/// Computes the single coalesced preamble pre-transfer barrier needed immediately before one
/// command buffer, or `None` when every prior submitted/in-batch access is already covered.
#[must_use]
pub(crate) fn plan_submit_pre_transfer_barrier<I, F>(
    checks: I,
    mut earlier_in_batch: F,
) -> Option<PreTransferBarrier>
where
    I: IntoIterator<Item = PreTransferCheck>,
    F: FnMut(usize) -> u8,
{
    let mut missing_reads = ACCESS_NONE;
    let mut missing_writes = ACCESS_NONE;
    for check in checks {
        let active = u32::from(check.submitted_bits) | u32::from(earlier_in_batch(check.key));
        if active == ACCESS_NONE {
            continue;
        }
        let (req_r, req_w) = required_read_write_stages(active);
        missing_reads |= req_r & !u32::from(check.covered_reads);
        missing_writes |= req_w & !u32::from(check.covered_writes);
    }
    if missing_reads == 0 && missing_writes == 0 {
        return None;
    }
    let src_stages = missing_reads | missing_writes;
    Some(PreTransferBarrier { src_stages, src_writes: writes_for_stages(missing_writes) })
}

/// Plans per-CB preamble pre-transfer barriers for a submission batch `[cb_0, cb_1, ...]` in exact
/// submission order, returning `(barriers, any_needed)`.
///
/// Only populates the batch-local map while a strictly later CB in the batch performs a transfer
/// write, so single-CB submissions and standard `[upload, render]` batches do zero map work.
#[must_use]
pub(crate) fn plan_batch_pre_transfer<'a, S, CI, AI>(
    prefix: Option<&'a S>,
    cbs: &'a [S],
    has_writes: impl Fn(&S) -> bool,
    checks_of: impl Fn(&'a S) -> CI,
    accesses_of: impl Fn(&'a S) -> AI,
) -> (SmallBuf<Option<PreTransferBarrier>, INLINE_BATCH_BUFFERS>, bool)
where
    CI: IntoIterator<Item = PreTransferCheck>,
    AI: IntoIterator<Item = (usize, u8)>,
{
    let total = usize::from(prefix.is_some()) + cbs.len();
    let mut out = SmallBuf::with_capacity(total);
    let mut last_writer = None;
    for (idx, cb) in prefix.into_iter().chain(cbs.iter()).enumerate() {
        if has_writes(cb) {
            last_writer = Some(idx);
        }
    }
    let Some(last_writer) = last_writer else {
        out.extend(core::iter::repeat_n(None, total));
        return (out, false);
    };
    let mut earlier = EarlierAccess::new();
    let mut any = false;
    for (idx, cb) in prefix.into_iter().chain(cbs.iter()).enumerate() {
        if idx > last_writer {
            out.push(None);
            continue;
        }
        let barrier = if has_writes(cb) {
            plan_submit_pre_transfer_barrier(checks_of(cb), |key| earlier.get(key))
        } else {
            None
        };
        any |= barrier.is_some();
        out.push(barrier);
        if idx < last_writer {
            for (key, bits) in accesses_of(cb) {
                earlier.or_insert(key, bits);
            }
        }
    }
    (out, any)
}

#[cfg(test)]
#[path = "buffer_hazard_tests.rs"]
mod tests;
