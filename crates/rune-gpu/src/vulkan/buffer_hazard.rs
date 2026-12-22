//! Lock-free per-buffer GPU access tracking and pre-transfer WAR/WAW barrier planning for Vulkan.
//!
//! Kept free of `rune-vk-ffi` types so the atomic publication protocol and barrier coalescing
//! state machine compile and unit-test on every host target without a Vulkan loader.

#![forbid(unsafe_code)]
#![cfg_attr(not(any(target_os = "linux", target_os = "android")), allow(dead_code))]

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::types::ShaderStages;

/// Total number of tracked access/stage flag bits (`0..ACCESS_BIT_COUNT`).
pub(crate) const ACCESS_BIT_COUNT: usize = 8;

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
/// Tracks which prior pipeline stages already have an execution dependency (`covered_read_stages`)
/// and memory write availability (`covered_write_stages`) to `TRANSFER` since the last pass end,
/// raw command, or non-batched transfer read.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PreTransferTracker {
    covered_read_stages: u32,
    covered_write_stages: u32,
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

    /// Clears all accumulated coverage after a pass ends, a raw command executes, or the encoder
    /// is discarded, and advances the batch generation.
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
        self.batch_gen = self.batch_gen.wrapping_add(1).max(1);
    }

    /// Invalidates `TRANSFER` coverage after a buffer read executed outside `PendingTransferBatch`
    /// (such as `copy_buffer_to_texture`) with no subsequent transfer-to-transfer barrier.
    #[inline]
    pub(crate) fn on_transfer_read(&mut self) {
        self.covered_read_stages &= !ACCESS_TRANSFER;
        self.covered_write_stages &= !ACCESS_TRANSFER;
    }

    /// Returns the minimal barrier needed before a transfer write to a buffer with `needed` active
    /// access bits, or `None` when every required stage and write is already covered.
    #[must_use]
    pub(crate) fn plan_barrier(&mut self, needed: u32) -> Option<PreTransferBarrier> {
        let needed_stages = needed & ACCESS_STAGE_MASK;
        let mut needed_write_stages = ACCESS_NONE;
        if (needed & ACCESS_SHADER_WRITE) != 0 {
            needed_write_stages |= needed_stages & ACCESS_SHADER_STAGE_MASK;
        }
        if (needed & ACCESS_TRANSFER_WRITE) != 0 {
            needed_write_stages |= ACCESS_TRANSFER;
        }
        let missing_reads = needed_stages & !self.covered_read_stages;
        let missing_writes = needed_write_stages & !self.covered_write_stages;
        if missing_reads == 0 && missing_writes == 0 {
            return None;
        }
        let src_stages = missing_reads | missing_writes;
        let mut src_writes = ACCESS_NONE;
        if (missing_writes & ACCESS_SHADER_STAGE_MASK) != 0 {
            src_writes |= ACCESS_SHADER_WRITE;
        }
        if (missing_writes & ACCESS_TRANSFER) != 0 {
            src_writes |= ACCESS_TRANSFER_WRITE;
        }
        self.covered_read_stages |= src_stages;
        if (src_writes & ACCESS_SHADER_WRITE) != 0 {
            self.covered_write_stages |= src_stages & ACCESS_SHADER_STAGE_MASK;
        }
        if (src_writes & ACCESS_TRANSFER_WRITE) != 0 {
            self.covered_write_stages |= src_stages & ACCESS_TRANSFER;
        }
        #[cfg(test)]
        {
            self.emitted = self.emitted.saturating_add(1);
        }
        Some(PreTransferBarrier { src_stages, src_writes })
    }
}

/// Pure-Rust per-encoder entry tracking which access bits an encoder added to one buffer and
/// whether each bit belongs solely to the currently open `PendingTransferBatch`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct LocalAccessRecord {
    bits: u8,
    batch_only: u8,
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

#[cfg(test)]
mod tests {
    use crate::types::ShaderStages;

    use super::{
        ACCESS_COMPUTE_SHADER, ACCESS_DRAW_INDIRECT, ACCESS_FRAGMENT_SHADER, ACCESS_NONE,
        ACCESS_SHADER_WRITE, ACCESS_TRANSFER, ACCESS_TRANSFER_WRITE, ACCESS_VERTEX_INPUT,
        ACCESS_VERTEX_SHADER, BufferAccessState, LocalAccessRecord, PreTransferBarrier,
        PreTransferTracker, binding_buffer_access, filter_shader_access,
    };

    #[test]
    fn fresh_buffer_needs_no_barrier() {
        let buf = BufferAccessState::default();
        let mut tracker = PreTransferTracker::new();
        assert_eq!(buf.active_bits(0, ACCESS_NONE), ACCESS_NONE);
        assert_eq!(tracker.plan_barrier(buf.active_bits(0, ACCESS_NONE)), None);
        assert_eq!(tracker.emitted, 0);
    }

    #[test]
    fn in_flight_submitted_read_emits_execution_only_war_barrier() {
        let buf = BufferAccessState::default();
        let stages = ACCESS_VERTEX_INPUT | ACCESS_VERTEX_SHADER | ACCESS_FRAGMENT_SHADER;
        let mut rec = LocalAccessRecord::new(&buf, stages as u8, false, 1);
        rec.commit(&buf, 10);

        let mut tracker = PreTransferTracker::new();
        let needed = buf.active_bits(9, ACCESS_NONE);
        assert_eq!(needed, stages);
        assert_eq!(
            tracker.plan_barrier(needed),
            Some(PreTransferBarrier { src_stages: stages, src_writes: ACCESS_NONE })
        );
        assert_eq!(tracker.emitted, 1);
    }

    #[test]
    fn retired_submitted_read_needs_no_barrier() {
        let buf = BufferAccessState::default();
        let stages = ACCESS_VERTEX_INPUT | ACCESS_DRAW_INDIRECT;
        let mut rec = LocalAccessRecord::new(&buf, stages as u8, false, 1);
        rec.commit(&buf, 10);

        let mut tracker = PreTransferTracker::new();
        assert_eq!(tracker.plan_barrier(buf.active_bits(10, ACCESS_NONE)), None);
        assert_eq!(tracker.plan_barrier(buf.active_bits(11, ACCESS_NONE)), None);
        assert_eq!(tracker.emitted, 0);
    }

    #[test]
    fn unsubmitted_read_emits_war_barrier_and_cancel_clears_it() {
        let buf = BufferAccessState::default();
        let mut rec = LocalAccessRecord::new(&buf, ACCESS_FRAGMENT_SHADER as u8, false, 1);

        let mut t1 = PreTransferTracker::new();
        assert_eq!(
            t1.plan_barrier(buf.active_bits(100, ACCESS_NONE)),
            Some(PreTransferBarrier {
                src_stages: ACCESS_FRAGMENT_SHADER,
                src_writes: ACCESS_NONE,
            })
        );

        rec.cancel(&buf);
        // Double-cancel and post-cancel commit are harmless no-ops.
        rec.cancel(&buf);
        rec.commit(&buf, 101);

        let mut t2 = PreTransferTracker::new();
        assert_eq!(t2.plan_barrier(buf.active_bits(0, ACCESS_NONE)), None);
    }

    #[test]
    fn in_flight_writable_storage_emits_waw_memory_barrier() {
        for stage in [ACCESS_COMPUTE_SHADER, ACCESS_FRAGMENT_SHADER] {
            let buf = BufferAccessState::default();
            let bits = stage | ACCESS_SHADER_WRITE;
            let mut rec = LocalAccessRecord::new(&buf, bits as u8, false, 1);
            rec.commit(&buf, 5);

            let mut tracker = PreTransferTracker::new();
            assert_eq!(
                tracker.plan_barrier(buf.active_bits(4, ACCESS_NONE)),
                Some(PreTransferBarrier { src_stages: stage, src_writes: ACCESS_SHADER_WRITE })
            );
        }
    }

    #[test]
    fn in_flight_transfer_write_emits_waw_barrier() {
        let buf = BufferAccessState::default();
        let bits = ACCESS_TRANSFER | ACCESS_TRANSFER_WRITE;
        let mut rec = LocalAccessRecord::new(&buf, bits as u8, false, 1);
        rec.commit(&buf, 7);

        let mut tracker = PreTransferTracker::new();
        assert_eq!(
            tracker.plan_barrier(buf.active_bits(6, ACCESS_NONE)),
            Some(PreTransferBarrier {
                src_stages: ACCESS_TRANSFER,
                src_writes: ACCESS_TRANSFER_WRITE,
            })
        );
        assert_eq!(tracker.plan_barrier(buf.active_bits(7, ACCESS_NONE)), None);
    }

    #[test]
    fn coalesces_across_batch_and_fifty_disjoint_spans_on_same_buffer() {
        let instances = BufferAccessState::default();
        let mut prev = LocalAccessRecord::new(&instances, ACCESS_VERTEX_INPUT as u8, false, 1);
        prev.commit(&instances, 10);

        let other = BufferAccessState::default();
        let mut prev_other = LocalAccessRecord::new(&other, ACCESS_VERTEX_INPUT as u8, false, 1);
        prev_other.commit(&other, 10);

        let mut tracker = PreTransferTracker::new();
        let mut local: Option<LocalAccessRecord> = None;
        let tw = (ACCESS_TRANSFER | ACCESS_TRANSFER_WRITE) as u8;

        for span in 0..50u32 {
            // Simulate MAX_PENDING_SPANS = 32 trailing flush before span 32.
            if span == 32 {
                tracker.on_transfer_write_barrier();
            }
            let skip = local.map_or(ACCESS_NONE, |r| r.self_skip(tracker.batch_gen()));
            let _ = tracker.plan_barrier(instances.active_bits(9, skip));
            match local.as_mut() {
                Some(r) => r.record(&instances, tw, true, tracker.batch_gen()),
                None => local = Some(LocalAccessRecord::new(&instances, tw, true, tracker.batch_gen())),
            }
        }
        // Only the very first span emits a pre-transfer barrier; spans 2..50 are covered.
        assert_eq!(tracker.emitted, 1);

        // A second buffer with already-covered stages emits zero extra pre-transfer barriers.
        assert_eq!(tracker.plan_barrier(other.active_bits(9, ACCESS_NONE)), None);
        assert_eq!(tracker.emitted, 1);

        // Meanwhile a *separate* concurrent encoder MUST still see `instances`'s unsubmitted write.
        let mut peer = PreTransferTracker::new();
        assert_eq!(
            peer.plan_barrier(instances.active_bits(10, ACCESS_NONE)),
            Some(PreTransferBarrier {
                src_stages: ACCESS_TRANSFER,
                src_writes: ACCESS_TRANSFER_WRITE,
            })
        );

        local.as_mut().expect("recorded").cancel(&instances);
    }

    #[test]
    fn fresh_buffer_fifty_disjoint_spans_emit_zero_pre_transfer_barriers() {
        let buf = BufferAccessState::default();
        let mut tracker = PreTransferTracker::new();
        let mut local: Option<LocalAccessRecord> = None;
        let tw = (ACCESS_TRANSFER | ACCESS_TRANSFER_WRITE) as u8;

        for span in 0..50u32 {
            if span == 32 {
                tracker.on_transfer_write_barrier();
            }
            let skip = local.map_or(ACCESS_NONE, |r| r.self_skip(tracker.batch_gen()));
            assert_eq!(tracker.plan_barrier(buf.active_bits(0, skip)), None);
            match local.as_mut() {
                Some(r) => r.record(&buf, tw, true, tracker.batch_gen()),
                None => local = Some(LocalAccessRecord::new(&buf, tw, true, tracker.batch_gen())),
            }
        }
        assert_eq!(tracker.emitted, 0);
        local.as_mut().expect("recorded").cancel(&buf);
    }

    #[test]
    fn intra_encoder_pass_end_resets_coverage_and_re_emits_barrier() {
        let buf = BufferAccessState::default();
        let mut tracker = PreTransferTracker::new();
        let read_bits = (ACCESS_VERTEX_INPUT | ACCESS_VERTEX_SHADER | ACCESS_FRAGMENT_SHADER) as u8;

        // Render pass reads `buf` in this encoder, then ends.
        let mut rec = LocalAccessRecord::new(&buf, read_bits, false, tracker.batch_gen());
        tracker.reset();

        // Subsequent transfer write in the same encoder must emit a pre-transfer barrier.
        let skip = rec.self_skip(tracker.batch_gen());
        assert_eq!(skip, ACCESS_NONE);
        assert_eq!(
            tracker.plan_barrier(buf.active_bits(0, skip)),
            Some(PreTransferBarrier { src_stages: u32::from(read_bits), src_writes: ACCESS_NONE })
        );
        rec.cancel(&buf);
    }

    #[test]
    fn out_of_order_submit_keeps_remaining_unsubmitted_encoder_active() {
        let buf = BufferAccessState::default();
        let mut enc_a = LocalAccessRecord::new(&buf, ACCESS_VERTEX_INPUT as u8, false, 1);
        let mut enc_b = LocalAccessRecord::new(&buf, ACCESS_VERTEX_INPUT as u8, false, 1);

        // Encoder B submits at serial 11 and completes; Encoder A stays unsubmitted.
        enc_b.commit(&buf, 11);
        let mut enc_c = PreTransferTracker::new();
        assert_eq!(
            enc_c.plan_barrier(buf.active_bits(11, ACCESS_NONE)),
            Some(PreTransferBarrier { src_stages: ACCESS_VERTEX_INPUT, src_writes: ACCESS_NONE })
        );

        // Dropping Encoder A clears the unsubmitted reference.
        enc_a.cancel(&buf);
        let mut enc_d = PreTransferTracker::new();
        assert_eq!(enc_d.plan_barrier(buf.active_bits(11, ACCESS_NONE)), None);
    }

    #[test]
    fn retired_write_bit_does_not_turn_later_read_into_waw() {
        let buf = BufferAccessState::default();
        let mut f1 = LocalAccessRecord::new(
            &buf,
            (ACCESS_TRANSFER | ACCESS_TRANSFER_WRITE | ACCESS_FRAGMENT_SHADER) as u8,
            false,
            1,
        );
        f1.commit(&buf, 1);

        let mut f2 = LocalAccessRecord::new(&buf, ACCESS_FRAGMENT_SHADER as u8, false, 1);
        f2.commit(&buf, 2);

        // Frame 1 completed (1 <= 1), Frame 2 still in flight (2 > 1) -> WAR only, no write mask.
        let mut f3 = PreTransferTracker::new();
        assert_eq!(
            f3.plan_barrier(buf.active_bits(1, ACCESS_NONE)),
            Some(PreTransferBarrier {
                src_stages: ACCESS_FRAGMENT_SHADER,
                src_writes: ACCESS_NONE,
            })
        );
    }

    #[test]
    fn shader_write_coverage_tracks_per_stage_and_read_then_write() {
        let mut tracker = PreTransferTracker::new();

        // Fragment WAR first, then fragment WAW: second must still emit `SHADER_WRITE`.
        assert_eq!(
            tracker.plan_barrier(ACCESS_FRAGMENT_SHADER),
            Some(PreTransferBarrier {
                src_stages: ACCESS_FRAGMENT_SHADER,
                src_writes: ACCESS_NONE,
            })
        );
        assert_eq!(
            tracker.plan_barrier(ACCESS_FRAGMENT_SHADER | ACCESS_SHADER_WRITE),
            Some(PreTransferBarrier {
                src_stages: ACCESS_FRAGMENT_SHADER,
                src_writes: ACCESS_SHADER_WRITE,
            })
        );

        // Compute WAW is NOT covered by the earlier fragment WAW barrier.
        assert_eq!(
            tracker.plan_barrier(ACCESS_COMPUTE_SHADER | ACCESS_SHADER_WRITE),
            Some(PreTransferBarrier {
                src_stages: ACCESS_COMPUTE_SHADER,
                src_writes: ACCESS_SHADER_WRITE,
            })
        );

        // Combined fragment + compute WAW is now fully covered.
        assert_eq!(
            tracker.plan_barrier(
                ACCESS_FRAGMENT_SHADER | ACCESS_COMPUTE_SHADER | ACCESS_SHADER_WRITE
            ),
            None
        );
    }

    #[test]
    fn transfer_read_invalidates_transfer_coverage_and_barrier_restores_it() {
        let buf = BufferAccessState::default();
        let mut tracker = PreTransferTracker::new();
        tracker.on_transfer_write_barrier();
        let _ = tracker.plan_barrier(ACCESS_VERTEX_INPUT);

        // Non-batched `copy_buffer_to_texture` reads `buf` in TRANSFER.
        let mut rec = LocalAccessRecord::new(&buf, ACCESS_TRANSFER as u8, false, tracker.batch_gen());
        tracker.on_transfer_read();

        // Subsequent write must emit TRANSFER -> TRANSFER WAR, while VERTEX_INPUT stays covered.
        assert_eq!(
            tracker.plan_barrier(buf.active_bits(0, rec.self_skip(tracker.batch_gen()))),
            Some(PreTransferBarrier { src_stages: ACCESS_TRANSFER, src_writes: ACCESS_NONE })
        );
        assert_eq!(tracker.plan_barrier(ACCESS_VERTEX_INPUT), None);
        rec.cancel(&buf);
    }

    #[test]
    fn binding_and_filter_shader_access_masks_by_pass_kind() {
        let rw_comp = binding_buffer_access(ShaderStages::COMPUTE, true);
        assert_eq!(filter_shader_access(rw_comp, false), ACCESS_NONE);
        assert_eq!(filter_shader_access(rw_comp, true), ACCESS_COMPUTE_SHADER | ACCESS_SHADER_WRITE);

        let ro_all = binding_buffer_access(
            ShaderStages::VERTEX | ShaderStages::FRAGMENT | ShaderStages::COMPUTE,
            false,
        );
        assert_eq!(
            filter_shader_access(ro_all, false),
            ACCESS_VERTEX_SHADER | ACCESS_FRAGMENT_SHADER
        );
        assert_eq!(filter_shader_access(ro_all, true), ACCESS_COMPUTE_SHADER);

        let rw_frag_comp = binding_buffer_access(ShaderStages::FRAGMENT | ShaderStages::COMPUTE, true);
        assert_eq!(
            filter_shader_access(rw_frag_comp, false),
            ACCESS_FRAGMENT_SHADER | ACCESS_SHADER_WRITE
        );
        assert_eq!(
            filter_shader_access(rw_frag_comp, true),
            ACCESS_COMPUTE_SHADER | ACCESS_SHADER_WRITE
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn concurrent_submit_and_query_never_misses_active_access() {
        use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        use std::sync::Arc;

        let buf = Arc::new(BufferAccessState::default());
        let completed = Arc::new(AtomicU64::new(0));
        let done = Arc::new(AtomicBool::new(false));

        // Seed `s = 1` as unsubmitted BEFORE spawning the reader, then repeatedly advance
        // `completed` to `s - 1` only AFTER `s` is already recorded unsubmitted, and commit `s`
        // concurrently with the reader. Because `submitted_serial` is stamped before `unsubmitted`
        // decrements, the reader must NEVER observe `active == 0` when `comp < current_s`.
        let mut active_rec = LocalAccessRecord::new(&buf, ACCESS_VERTEX_INPUT as u8, false, 1);
        let b_reader = Arc::clone(&buf);
        let c_reader = Arc::clone(&completed);
        let d_reader = Arc::clone(&done);
        let reader = std::thread::spawn(move || {
            let mut misses = 0u64;
            while !d_reader.load(Ordering::Acquire) {
                let comp = c_reader.load(Ordering::Acquire);
                if b_reader.active_bits(comp, ACCESS_NONE) == ACCESS_NONE {
                    misses += 1;
                }
            }
            misses
        });

        for s in 1..=2000u64 {
            active_rec.commit(&buf, s);
            active_rec = LocalAccessRecord::new(&buf, ACCESS_VERTEX_INPUT as u8, false, 1);
            completed.store(s, Ordering::Release);
        }
        active_rec.commit(&buf, 2001);
        done.store(true, Ordering::Release);
        assert_eq!(reader.join().expect("reader thread"), 0);
        // Final check: once serial 2001 is committed and completed == 2000, bit stays active.
        assert_eq!(buf.active_bits(2000, ACCESS_NONE), ACCESS_VERTEX_INPUT);
        assert_eq!(buf.active_bits(2001, ACCESS_NONE), ACCESS_NONE);
    }
}
