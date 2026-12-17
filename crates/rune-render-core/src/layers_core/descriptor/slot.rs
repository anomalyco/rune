//! Cached descriptor bytes and GPU submission state for one physical slot.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use super::{DescriptorCommit, DescriptorCtx};

const STATE_EMPTY: u8 = 0;
const STATE_INVALIDATED: u8 = 1;
const STATE_VALID: u8 = 2;

/// Lock-free per-physical-slot synchronization shared between one [`SlotMeta`] and the
/// `on_submitted_work_done` guards of encoders that wrote to that physical GPU buffer slot.
///
/// Allocated lazily once per physical GPU slot and retained across invalidation and target
/// recycling so held encoders targeting the same physical GPU memory are never forgotten.
#[derive(Default)]
pub struct SlotSync {
    /// Total staged writes to this physical slot whose flushing encoder has neither completed on
    /// the GPU nor dropped unsubmitted.
    total_outstanding: AtomicU32,
    /// Monotonic non-zero submission sequence counter stamped synchronously at attach/submit time.
    /// Saturates to `0` (fail-closed) at `u32::MAX`.
    next_submit_seq: AtomicU32,
    /// Packed `(current_value_epoch << 32) | same_epoch_outstanding`.
    epoch_and_same: AtomicU64,
    /// Packed `(required_submit_seq << 32) | last_submitted_epoch`, stamped synchronously in
    /// `on_submit` (before any completion callback can run). Consecutive same-epoch submissions
    /// preserve `required_submit_seq` at the start of the uninterrupted run so pipelined frames
    /// converge once the earliest same-epoch encoder completes; any epoch switch overwrites both
    /// fields synchronously. `last_submitted_epoch == 0` means cleared/invalidated (fail closed).
    last_submitted: AtomicU64,
    /// Highest `submit_seq` whose `on_submitted_work_done` callback has completed on the GPU.
    completed_submit_seq: AtomicU32,
}

impl SlotSync {
    #[inline]
    fn pack(hi: u32, lo: u32) -> u64 {
        (u64::from(hi) << 32) | u64::from(lo)
    }

    #[inline]
    fn current_epoch(&self) -> u32 {
        (self.epoch_and_same.load(Ordering::Acquire) >> 32) as u32
    }

    /// Returns `Some(required_submit_seq)` iff zero conflicting unsubmitted or in-flight writers
    /// remain (`total == same` at `epoch`) and the most recent submission on this slot actually
    /// wrote `epoch` (`req_seq != 0 && last_submitted_epoch == epoch`).
    #[inline]
    fn submitted_req_seq(&self, epoch: u32) -> Option<u32> {
        if epoch == 0 {
            return None;
        }
        // Acquire `total_outstanding` first (paired with `on_complete`/`on_drop`'s final Release
        // fetch_sub): observing zero conflicting writers guarantees `last_submitted` and
        // `completed_submit_seq` reflect every prior completion.
        let total = self.total_outstanding.load(Ordering::Acquire);
        let packed = self.epoch_and_same.load(Ordering::Acquire);
        let same = packed as u32;
        let submitted = self.last_submitted.load(Ordering::Acquire);
        let req_seq = (submitted >> 32) as u32;
        let last_sub_epoch = submitted as u32;
        (total == same
            && (packed >> 32) as u32 == epoch
            && req_seq != 0
            && last_sub_epoch == epoch)
            .then_some(req_seq)
    }

    #[inline]
    fn is_submitted(&self, epoch: u32) -> bool {
        self.submitted_req_seq(epoch).is_some()
    }

    /// True iff [`Self::is_submitted`] holds AND a submission at or after the latest transition to
    /// `epoch` has completed on the GPU (`completed_submit_seq >= required_submit_seq`).
    #[inline]
    fn is_confirmed(&self, epoch: u32) -> bool {
        self.submitted_req_seq(epoch)
            .is_some_and(|req_seq| self.completed_submit_seq.load(Ordering::Acquire) >= req_seq)
    }

    #[inline]
    fn begin_same_epoch(&self, epoch: u32) {
        self.total_outstanding.fetch_add(1, Ordering::AcqRel);
        let mut cur = self.epoch_and_same.load(Ordering::Acquire);
        loop {
            debug_assert_eq!((cur >> 32) as u32, epoch);
            let next = Self::pack(epoch, (cur as u32).saturating_add(1));
            match self.epoch_and_same.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
    }

    #[inline]
    fn begin_new_epoch(&self, new_epoch: u32) {
        self.total_outstanding.fetch_add(1, Ordering::AcqRel);
        self.epoch_and_same
            .store(Self::pack(new_epoch, 1), Ordering::Release);
    }

    #[inline]
    fn clear_confirmed(&self) {
        self.last_submitted.store(0, Ordering::Release);
    }

    /// Stamps queue submission order synchronously when the batch is attached to an encoder.
    #[inline]
    pub(super) fn on_submit(&self, batch_epoch: u32) -> u32 {
        let seq = loop {
            let cur = self.next_submit_seq.load(Ordering::Relaxed);
            if cur == u32::MAX {
                self.last_submitted.store(0, Ordering::Release);
                return 0;
            }
            let next = cur + 1;
            if self
                .next_submit_seq
                .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                break next;
            }
        };
        let mut cur = self.last_submitted.load(Ordering::Acquire);
        loop {
            let cur_seq = (cur >> 32) as u32;
            let cur_epoch = cur as u32;
            if cur_epoch == batch_epoch && cur_seq != 0 {
                break;
            }
            let next = Self::pack(seq, batch_epoch);
            match self.last_submitted.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
        seq
    }

    #[inline]
    fn decrement_same_if_matching(&self, batch_epoch: u32) {
        let mut cur = self.epoch_and_same.load(Ordering::Acquire);
        while (cur >> 32) as u32 == batch_epoch {
            let same = cur as u32;
            if same == 0 {
                break;
            }
            let next = Self::pack(batch_epoch, same - 1);
            match self.epoch_and_same.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
    }

    #[inline]
    pub(super) fn on_complete(&self, batch_epoch: u32, submit_seq: u32) {
        if submit_seq != 0 {
            let cur = self.last_submitted.load(Ordering::Acquire);
            let cur_epoch = cur as u32;
            if cur_epoch == batch_epoch {
                self.completed_submit_seq
                    .fetch_max(submit_seq, Ordering::Release);
            } else if cur_epoch != 0 {
                // A conflicting epoch completed while another epoch was last submitted (for
                // example a held encoder submitted late out of attach order): fail closed so the
                // overwritten epoch re-uploads unconditionally.
                let _cleared = self.last_submitted.compare_exchange(
                    cur,
                    0,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
            }
        }
        self.decrement_same_if_matching(batch_epoch);
        self.total_outstanding.fetch_sub(1, Ordering::Release);
    }

    #[inline]
    pub(super) fn on_drop(&self, batch_epoch: u32) {
        self.decrement_same_if_matching(batch_epoch);
        self.total_outstanding.fetch_sub(1, Ordering::Release);
    }
}

/// Shared fail-closed confirmation metadata for one physical descriptor slot (either inline in
/// [`DescriptorSlot`] or parallel to contiguous CPU mirrors in `LayerSlabs`).
#[derive(Default)]
pub struct SlotMeta {
    lost_gen: u64,
    error_gen: u64,
    epoch: u32,
    state: u8,
    sync: Option<Arc<SlotSync>>,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<SlotMeta>() <= 32);
};

impl SlotMeta {
    #[inline]
    pub const fn new() -> Self {
        Self {
            lost_gen: 0,
            error_gen: 0,
            epoch: 0,
            state: STATE_EMPTY,
            sync: None,
        }
    }

    #[inline]
    pub fn has_bytes(&self) -> bool {
        self.state != STATE_EMPTY
    }

    #[inline]
    pub fn is_valid_for(&self, ctx: DescriptorCtx) -> bool {
        !ctx.device_lost
            && self.state == STATE_VALID
            && self.lost_gen == ctx.lost_gen
            && self.error_gen == ctx.error_gen
    }

    #[inline]
    pub fn is_confirmed_for(&self, ctx: DescriptorCtx) -> bool {
        self.is_valid_for(ctx)
            && self
                .sync
                .as_ref()
                .is_some_and(|s| s.is_confirmed(self.epoch))
    }

    /// True iff this physical slot is valid for `ctx`, has no conflicting-epoch writers, and its
    /// most recent submission wrote `self.epoch`.
    #[inline]
    pub fn is_submitted_for(&self, ctx: DescriptorCtx) -> bool {
        self.is_valid_for(ctx)
            && self
                .sync
                .as_ref()
                .is_some_and(|s| s.is_submitted(self.epoch))
    }

    /// Invalidates confirmation while retaining cached bytes and `sync` (for held encoders).
    #[inline]
    pub fn invalidate(&mut self) {
        if self.state == STATE_VALID {
            self.state = STATE_INVALIDATED;
        }
        if let Some(sync) = &self.sync {
            sync.clear_confirmed();
        }
    }

    /// Marks that this slot holds staged bytes while forcing it unconfirmed (`STATE_INVALIDATED`)
    /// so slab growth still re-uploads it and `is_confirmed_for` remains `false`.
    #[inline]
    pub fn mark_unconfirmed_bytes(&mut self) {
        self.state = STATE_INVALIDATED;
        if let Some(sync) = &self.sync {
            sync.clear_confirmed();
        }
    }

    /// Resets cached identity when recycling a physical target/slot while retaining `sync` and
    /// monotonic `epoch` so held encoders targeting the same physical GPU slot still invalidate it.
    #[inline]
    pub fn reset(&mut self) {
        self.state = STATE_EMPTY;
        if let Some(sync) = &self.sync {
            sync.clear_confirmed();
        }
    }

    /// Detaches the old physical buffer's `SlotSync` after slab growth allocates a fresh GPU buffer.
    #[inline]
    pub fn on_new_buffer(&mut self) {
        self.sync = None;
    }

    #[inline]
    fn next_epoch(&mut self) -> u32 {
        let mut next = self.epoch.wrapping_add(1);
        if next == 0 {
            next = 1;
        }
        self.epoch = next;
        next
    }

    /// Advances this slot to a fresh valid epoch for newly staged bytes.
    #[inline]
    pub fn stage_new_value(&mut self, ctx: DescriptorCtx) -> u32 {
        self.lost_gen = ctx.lost_gen;
        self.error_gen = ctx.error_gen;
        self.state = STATE_VALID;
        self.next_epoch()
    }

    /// Records a physical GPU write flushed into `staging` for this slot (including coalesced
    /// neighbor or gap slots inside a slab dirty range).
    #[inline]
    pub fn record_flushed_write(&mut self, ctx: DescriptorCtx, commit: &mut DescriptorCommit) {
        if self.is_valid_for(ctx) {
            let sync = self
                .sync
                .get_or_insert_with(|| Arc::new(SlotSync::default()));
            if sync.current_epoch() == self.epoch {
                sync.begin_same_epoch(self.epoch);
            } else {
                sync.begin_new_epoch(self.epoch);
            }
            commit.record_write(sync, self.epoch);
        } else {
            let gap_epoch = self.next_epoch();
            let sync = self
                .sync
                .get_or_insert_with(|| Arc::new(SlotSync::default()));
            sync.begin_new_epoch(gap_epoch);
            commit.record_write(sync, gap_epoch);
        }
    }
}

/// Exact-byte upload cache for one fixed-size physical GPU descriptor buffer (`N` bytes).
pub struct DescriptorSlot<const N: usize> {
    bytes: [u8; N],
    meta: SlotMeta,
}

impl<const N: usize> Default for DescriptorSlot<N> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> DescriptorSlot<N> {
    #[inline]
    pub const fn new() -> Self {
        Self {
            bytes: [0u8; N],
            meta: SlotMeta::new(),
        }
    }

    /// Invalidates confirmation while retaining `sync` for held encoders targeting this buffer.
    #[inline]
    pub fn invalidate(&mut self) {
        self.meta.invalidate();
    }

    #[inline]
    pub fn is_confirmed_for(&self, ctx: DescriptorCtx) -> bool {
        self.meta.is_confirmed_for(ctx)
    }

    /// Returns `true` when `next` (`N` exact raw bytes) must be uploaded to the GPU buffer.
    #[inline]
    pub fn needs_upload(
        &mut self,
        next: &[u8],
        ctx: DescriptorCtx,
        commit: &mut DescriptorCommit,
    ) -> bool {
        if ctx.device_lost || next.len() != N {
            self.meta.invalidate();
            return true;
        }
        let same_value = self.meta.is_valid_for(ctx) && self.bytes.as_slice() == next;
        if same_value {
            if self.meta.is_confirmed_for(ctx) {
                return false;
            }
            let sync = self
                .meta
                .sync
                .get_or_insert_with(|| Arc::new(SlotSync::default()));
            if sync.current_epoch() == self.meta.epoch {
                sync.begin_same_epoch(self.meta.epoch);
            } else {
                sync.begin_new_epoch(self.meta.epoch);
            }
            commit.record_write(sync, self.meta.epoch);
            return true;
        }
        self.bytes.copy_from_slice(next);
        let epoch = self.meta.stage_new_value(ctx);
        let sync = self
            .meta
            .sync
            .get_or_insert_with(|| Arc::new(SlotSync::default()));
        sync.begin_new_epoch(epoch);
        commit.record_write(sync, epoch);
        true
    }
}
