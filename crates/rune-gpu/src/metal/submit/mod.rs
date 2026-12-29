//! Submission: values on the shared event, the held frame buffer, staged writes, retirement of
//! what command buffers used, and the callbacks that wait on it.

mod encoders;
mod pace;
mod retire;

#[cfg(test)]
mod tests;

use std::any::Any;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use rune_objc::metal::{MTLBlitCommandEncoder, MTLCommandBuffer, MTLCommandBufferStatus};
use rune_objc::quartz_core::CAMetalDrawable;
use rune_core::sync::MutexGuard;
pub(in crate::metal) type BufferMapCallback = Box<dyn FnOnce(Result<(), crate::types::BufferAsyncError>) + Send + 'static>;
pub(in crate::metal) type BoxSubmittedWorkDoneCallback = Box<dyn FnOnce() + Send + 'static>;
pub(in crate::metal) type BoxDeviceLostCallback = Box<dyn FnOnce(crate::types::DeviceLostReason, String) + Send + 'static>;

use self::pace::PaceWaiter;
use super::pool::{SubmitPool, SubmitSlots};
use super::resource::ViewRaw;
use super::{Obj, Shared};

#[cfg(test)]
pub(super) use self::encoders::MAX_IN_FLIGHT_CHUNK_CBS;
pub(super) use self::encoders::blit_encoders_created;
#[cfg(target_os = "macos")]
pub(super) use self::pace::ArmedPaceWake;
pub(super) use self::pace::{DrainOutcome, FrameEntry, IN_FLIGHT, PaceWake};
pub(super) use self::retire::shared_texture_waits;

/// Emptied keep lists kept for the next encoders, so a steady frame allocates none.
const SPARE_KEEPS: usize = 8;
/// Hard spike threshold: capacities above this shrink immediately when `used <= capacity / 4`.
const KEEP_SHRINK_THRESHOLD: usize = 2048;
/// Soft spike threshold: capacities above this shrink after `KEEP_SMALL_STREAK` consecutive
/// small-use recycles (`used <= capacity / 4`), avoiding per-frame grow/shrink thrash on
/// sustained medium frames.
const KEEP_SOFT_THRESHOLD: usize = 512;
const KEEP_SMALL_STREAK: u8 = 4;
const KEEP_SHRINK_TARGET: usize = 128;

fn trim_reused_vec<T>(vec: &mut Vec<T>, used: usize, small_streak: &mut u8) {
    let cap = vec.capacity();
    if cap > KEEP_SHRINK_THRESHOLD && used <= cap / 4 {
        vec.shrink_to(KEEP_SHRINK_TARGET);
        *small_streak = 0;
    } else if cap > KEEP_SOFT_THRESHOLD && used <= cap / 4 {
        *small_streak = small_streak.saturating_add(1);
        if *small_streak >= KEEP_SMALL_STREAK {
            vec.shrink_to(KEEP_SHRINK_TARGET);
            *small_streak = 0;
        }
    } else {
        *small_streak = 0;
    }
}

pub(super) const SLOT_PENDING: u64 = 0;
const SLOT_CANCELLED: u64 = u64::MAX;

fn reclaim_submit_slot(
    spare: &mut Option<crate::SubmitSlot>,
    pool: Option<&SubmitPool>,
    mut slot: crate::SubmitSlot,
) {
    let Some(atomic) = Arc::get_mut(&mut slot) else {
        return;
    };
    *atomic.get_mut() = SLOT_PENDING;
    if spare.is_none() {
        *spare = Some(slot);
    } else if let Some(pool) = pool {
        pool.recycle_submit_slot(slot);
    }
}

/// Per-shared-texture usage and per-encoder submission tracker stored on `TextureRaw::uses`.
///
/// Each unsubmitted `Keep` that references this texture registers a lightweight `SubmitSlot`
/// (`Arc<AtomicU64>`) in `open_slots`. `capture_fence` snapshots only the specific `SubmitSlot`s
/// open at free time plus `last_submit`, so overlapping newer encoders can never starve fence
/// promotion.
#[derive(Debug, Default)]
pub(crate) struct TextureUses {
    /// Total live `Keep` entries referencing this texture (unsubmitted + submitted).
    active: AtomicUsize,
    /// Highest queue submission serial stamped on any `Keep` referencing this texture.
    last_submit: AtomicU64,
    /// Open (unsubmitted) encoder submission cells currently referencing this texture.
    open_slots: rune_core::sync::Mutex<Vec<crate::SubmitSlot>>,
}

impl TextureUses {
    pub(crate) fn new() -> Self {
        Self {
            active: AtomicUsize::new(0),
            last_submit: AtomicU64::new(0),
            open_slots: rune_core::sync::Mutex::new(Vec::new()),
        }
    }

    #[inline]
    pub(crate) fn active(&self) -> usize {
        self.active.load(Ordering::Acquire)
    }

    fn begin_use(&self, slot: &crate::SubmitSlot) {
        self.active.fetch_add(1, Ordering::AcqRel);
        let mut open = self.open_slots.lock();
        open.retain(|s| s.load(Ordering::Acquire) == SLOT_PENDING);
        if !open.iter().any(|s| Arc::ptr_eq(s, slot)) {
            open.push(Arc::clone(slot));
        }
    }

    fn prune_closed_slots(&self) {
        let mut open = self.open_slots.lock();
        open.retain(|s| s.load(Ordering::Acquire) == SLOT_PENDING);
    }

    #[inline]
    fn record_submit(&self, value: u64) {
        self.last_submit.fetch_max(value, Ordering::AcqRel);
    }

    #[inline]
    fn retire_submitted_use(&self) {
        self.active.fetch_sub(1, Ordering::AcqRel);
    }

    #[inline]
    fn cancel_unsubmitted_use(&self) {
        self.prune_closed_slots();
        self.active.fetch_sub(1, Ordering::AcqRel);
    }

    pub(crate) fn capture_fence(&self) -> crate::SharedTextureFence {
        let (base_serial, pending_slots) = {
            let mut open = self.open_slots.lock();
            open.retain(|s| s.load(Ordering::Acquire) == SLOT_PENDING);
            let serial = self.last_submit.load(Ordering::Acquire);
            if open.is_empty() {
                (serial, None)
            } else {
                (serial, Some(open.clone()))
            }
        };
        if let Some(slots) = pending_slots {
            return crate::SharedTextureFence::PendingEncode { base_serial, slots };
        }
        if self.active.load(Ordering::Acquire) == 0 {
            return crate::SharedTextureFence::Idle;
        }
        let serial = base_serial.max(self.last_submit.load(Ordering::Acquire));
        if serial == 0 {
            crate::SharedTextureFence::Idle
        } else {
            crate::SharedTextureFence::Submission(serial)
        }
    }

    pub(crate) fn is_fence_complete(
        &self,
        signaled: u64,
        fence: &mut crate::SharedTextureFence,
    ) -> bool {
        match fence {
            crate::SharedTextureFence::Idle => true,
            crate::SharedTextureFence::Submission(serial) => {
                if signaled >= *serial || self.active.load(Ordering::Acquire) == 0 {
                    *fence = crate::SharedTextureFence::Idle;
                    true
                } else {
                    false
                }
            }
            crate::SharedTextureFence::PendingEncode { base_serial, slots } => {
                let mut max_serial = *base_serial;
                slots.retain(|slot| {
                    let val = slot.load(Ordering::Acquire);
                    if val == SLOT_PENDING {
                        true
                    } else {
                        if val != SLOT_CANCELLED {
                            max_serial = max_serial.max(val);
                        }
                        false
                    }
                });
                *base_serial = max_serial;
                if slots.is_empty() {
                    if max_serial == 0
                        || signaled >= max_serial
                        || self.active.load(Ordering::Acquire) == 0
                    {
                        *fence = crate::SharedTextureFence::Idle;
                        true
                    } else {
                        *fence = crate::SharedTextureFence::Submission(max_serial);
                        false
                    }
                } else {
                    false
                }
            }
        }
    }
}

/// Width of the inline recent-pointer coalescing rings in [`Keep`] (must be a power of two).
const KEEP_RECENT: usize = 8;

/// What a command buffer uses, kept alive until it completes, plus in-flight shared texture
/// usage guards decremented when the buffer retires or is dropped.
///
/// Two 8-way recent-pointer rings (`recent_obj`, `recent_tex`) coalesce repeated retentions of
/// the same resource within one command buffer into a single `Arc` clone and a single
/// `texture_uses` atomic increment/decrement pair. Retained items stay alive until [`Keep::clear`]
/// (or transfer via [`Keep::append`]), so an address in the ring cannot be freed or reused while
/// present.
#[derive(Debug, Default)]
pub(super) struct Keep {
    objects: Vec<Arc<dyn Any + Send + Sync>>,
    texture_uses: Vec<Arc<TextureUses>>,
    submit_slots: SubmitSlots,
    spare_slot: Option<crate::SubmitSlot>,
    recent_obj: [usize; KEEP_RECENT],
    recent_tex: [usize; KEEP_RECENT],
    recent_obj_next: u8,
    recent_tex_next: u8,
    objects_small_streak: u8,
    texture_uses_small_streak: u8,
    submitted: bool,
}

impl Keep {
    pub(super) fn with_capacity(capacity: usize) -> Self {
        Keep {
            objects: Vec::with_capacity(capacity),
            texture_uses: Vec::new(),
            submit_slots: SubmitSlots::default(),
            spare_slot: None,
            recent_obj: [0; KEEP_RECENT],
            recent_tex: [0; KEEP_RECENT],
            recent_obj_next: 0,
            recent_tex_next: 0,
            objects_small_streak: 0,
            texture_uses_small_streak: 0,
            submitted: false,
        }
    }

    #[inline]
    fn record_obj(&mut self, addr: usize) {
        const { assert!(KEEP_RECENT.is_power_of_two()) };
        let idx = usize::from(self.recent_obj_next);
        self.recent_obj[idx] = addr;
        self.recent_obj_next = ((idx + 1) & (KEEP_RECENT - 1)) as u8;
    }

    #[inline]
    fn record_tex(&mut self, addr: usize) {
        const { assert!(KEEP_RECENT.is_power_of_two()) };
        let idx = usize::from(self.recent_tex_next);
        self.recent_tex[idx] = addr;
        self.recent_tex_next = ((idx + 1) & (KEEP_RECENT - 1)) as u8;
    }

    #[inline]
    fn clear_recent(&mut self) {
        self.recent_obj = [0; KEEP_RECENT];
        self.recent_tex = [0; KEEP_RECENT];
        self.recent_obj_next = 0;
        self.recent_tex_next = 0;
    }

    pub(super) fn push(&mut self, item: Arc<dyn Any + Send + Sync>) {
        let addr = Arc::as_ptr(&item).cast::<()>().addr();
        if self.recent_obj.contains(&addr) {
            return;
        }
        self.record_obj(addr);
        self.objects.push(item);
    }

    /// Retains `item` without cloning its `Arc` when its pointer is already in the recent ring.
    #[inline]
    pub(super) fn retain<T: Any + Send + Sync>(&mut self, item: &Arc<T>) {
        let addr = Arc::as_ptr(item).addr();
        if self.recent_obj.contains(&addr) {
            return;
        }
        self.record_obj(addr);
        self.objects
            .push(Arc::clone(item) as Arc<dyn Any + Send + Sync>);
    }

    pub(super) fn extend(&mut self, items: impl IntoIterator<Item = Arc<dyn Any + Send + Sync>>) {
        for item in items {
            self.push(item);
        }
    }

    pub(super) fn use_texture(&mut self, uses: &Arc<TextureUses>) {
        let addr = Arc::as_ptr(uses).addr();
        if self.recent_tex.contains(&addr) {
            return;
        }
        self.record_tex(addr);
        if self.submit_slots.is_empty() {
            let slot = self
                .spare_slot
                .take()
                .unwrap_or_else(|| Arc::new(AtomicU64::new(SLOT_PENDING)));
            self.submit_slots.push(slot);
        }
        uses.begin_use(self.submit_slots.first().expect("submit_slots non-empty"));
        self.texture_uses.push(Arc::clone(uses));
    }

    #[cfg(test)]
    pub(super) fn stamp_submit(&mut self, value: u64) {
        self.stamp_submit_with_pool(value, None);
    }

    pub(super) fn stamp_submit_with_pool(&mut self, value: u64, pool: Option<&SubmitPool>) {
        if self.submitted {
            return;
        }
        self.submitted = true;
        // Record `last_submit` BEFORE publishing `value` into per-encoder `submit_slots` so any
        // concurrent `capture_fence` that prunes a stamped slot always observes `last_submit >= value`.
        for uses in &self.texture_uses {
            uses.record_submit(value);
        }
        self.submit_slots.store_all(value);
        for uses in &self.texture_uses {
            uses.prune_closed_slots();
        }
        let spare = &mut self.spare_slot;
        self.submit_slots
            .drain_each(|slot| reclaim_submit_slot(spare, pool, slot));
    }

    pub(super) fn texture_use_count(&self, uses: &Arc<TextureUses>) -> usize {
        self.texture_uses
            .iter()
            .filter(|u| Arc::ptr_eq(u, uses))
            .count()
    }

    pub(super) fn uses_texture(&self, uses: &Arc<TextureUses>) -> bool {
        self.texture_uses.iter().any(|u| Arc::ptr_eq(u, uses))
    }

    pub(super) fn append(&mut self, other: &mut Self) {
        debug_assert!(!self.submitted && !other.submitted);
        self.objects.append(&mut other.objects);
        self.texture_uses.append(&mut other.texture_uses);
        self.submit_slots.append(&mut other.submit_slots);
        other.clear_recent();
    }

    pub(super) fn clear(&mut self) {
        self.clear_with_pool(None);
    }

    pub(super) fn clear_with_pool(&mut self, pool: Option<&SubmitPool>) {
        self.clear_recent();
        let was_submitted = self.submitted;
        self.submitted = false;
        if !was_submitted {
            self.submit_slots.store_all(SLOT_CANCELLED);
        }
        for uses in self.texture_uses.drain(..) {
            if was_submitted {
                uses.retire_submitted_use();
            } else {
                uses.cancel_unsubmitted_use();
            }
        }
        let spare = &mut self.spare_slot;
        self.submit_slots.drain_each(|slot| {
            if !was_submitted {
                reclaim_submit_slot(spare, pool, slot);
            }
        });
        if let Some(pool) = pool {
            for item in self.objects.drain(..) {
                if let Ok(view) = item.downcast::<ViewRaw>() {
                    pool.recycle_view_raw(view);
                }
            }
        } else {
            self.objects.clear();
        }
    }

    /// Empties the keep list and trims spike-bloated backing storage before returning it to
    /// `State::spare` (immediately above 2048 when `used <= cap / 4`, or after 4 consecutive
    /// small-use recycles above 512 so sustained medium frames do not thrash).
    #[cfg(test)]
    pub(super) fn clear_for_reuse(&mut self) {
        self.clear_for_reuse_with_pool(None);
    }

    pub(super) fn clear_for_reuse_with_pool(&mut self, pool: Option<&SubmitPool>) {
        let objects_used = self.objects.len();
        let textures_used = self.texture_uses.len();
        self.clear_with_pool(pool);
        trim_reused_vec(&mut self.objects, objects_used, &mut self.objects_small_streak);
        trim_reused_vec(&mut self.texture_uses, textures_used, &mut self.texture_uses_small_streak);
        self.submit_slots.trim_overflow();
    }

    pub(super) fn seed_slot(&mut self, slot: crate::SubmitSlot) {
        if self.spare_slot.is_none() {
            self.spare_slot = Some(slot);
        }
    }

    pub(super) fn clear_spare_slot(&mut self) {
        self.spare_slot = None;
    }

    #[cfg(test)]
    pub(super) fn spare_slot_ptr(&self) -> Option<usize> {
        self.spare_slot.as_ref().map(|s| Arc::as_ptr(s).addr())
    }

    pub(super) fn capacity(&self) -> usize {
        self.objects.capacity() + self.texture_uses.capacity()
    }

    #[cfg(test)]
    pub(super) fn as_ptr(&self) -> *const Arc<dyn Any + Send + Sync> {
        self.objects.as_ptr()
    }

    #[cfg(test)]
    pub(super) fn objects_len(&self) -> usize {
        self.objects.len()
    }

    #[cfg(test)]
    pub(super) fn texture_uses_len(&self) -> usize {
        self.texture_uses.len()
    }
}

impl Drop for Keep {
    fn drop(&mut self) {
        self.clear();
    }
}

pub(super) enum Callback {
    Map(BufferMapCallback),
    Done(BoxSubmittedWorkDoneCallback),
    /// The device's loss, heard before the callbacks of what failed.
    Lost(BoxDeviceLostCallback, crate::types::DeviceLostReason, String),
}

/// A committed command buffer and the resources it references without retaining.
pub(super) struct Pending {
    pub(super) value: u64,
    pub(super) cb: Obj<MTLCommandBuffer>,
    pub(super) keep: Keep,
    pub(super) drawable: Option<Obj<CAMetalDrawable>>,
    pub(super) has_external_wait: bool,
}

/// A frame's command buffer waiting for `present` so `presentDrawable` lands on the same buffer.
pub(super) struct Held {
    pub(super) cb: Obj<MTLCommandBuffer>,
    pub(super) value: u64,
    pub(super) keep: Keep,
    pub(super) has_external_wait: bool,
}

/// Lazy render-pass clears queued since the last submit, committed before `uploads` and any
/// submitted command buffers, with no blit encoder.
struct Clears {
    cb: Obj<MTLCommandBuffer>,
    keep: Keep,
    pub(super) passes: u32,
}

/// Writes staged since the last submit, committed ahead of it.
struct Uploads {
    blit: Obj<MTLBlitCommandEncoder>,
    cb: Obj<MTLCommandBuffer>,
    keep: Keep,
}

#[derive(Default)]
pub(crate) struct State {
    /// The value the last submitted command buffer signals when it completes.
    pub(super) last: u64,
    /// The highest value whose command buffer has reached `Completed` or `Error` and been retired.
    retired: u64,
    /// A frame's command buffer waiting for its drawable's present. While one is held it is the
    /// last assigned value, and every other commit commits it first.
    pub(super) held: Option<Held>,
    clears: Option<Clears>,
    uploads: Option<Uploads>,
    retire: VecDeque<Pending>,
    pub(super) callbacks: VecDeque<(u64, Callback)>,
    /// Callbacks popped from `callbacks` and currently executing outside the state lock.
    running: usize,
    /// Thread currently owning the single-threaded callback dispatch loop and the serial of the
    /// callback it is running, guarded by `Shared::state` alongside `callbacks`.
    dispatch: Option<(std::thread::ThreadId, u64)>,
    pub(super) frames: VecDeque<FrameEntry>,
    pub(super) spare: Vec<Keep>,
    pace_thread: crate::pace_state::PaceThreadState<Arc<PaceWaiter>>,
}

impl State {
    /// Whether no submitted or held GPU work remains and no callbacks are queued or running.
    fn queue_empty(&self) -> bool {
        self.retire.is_empty()
            && self.held.is_none()
            && self.callbacks.is_empty()
            && self.running == 0
            && self.dispatch.is_none()
    }

    /// Reuses a pooled keep list or allocates one with `default_capacity`.
    fn take_keep(&mut self, default_capacity: usize) -> Keep {
        self.spare
            .pop()
            .unwrap_or_else(|| Keep::with_capacity(default_capacity))
    }

    /// Drops front presented-frame entries whose command buffers have already been retired (and
    /// thus whose `CAMetalDrawable`s are already back in the layer pool).
    fn prune_retired_frames(&mut self, signaled: u64) {
        let retired = self.retired;
        let oldest_pending = self.retire.front().map(|p| p.value);
        while self
            .frames
            .front()
            .is_some_and(|f| value_retired(f.value, retired, signaled, oldest_pending))
        {
            self.frames.pop_front();
        }
    }

    /// Counts unretired frames for `surface_id` (or across all surfaces when `None`) and returns
    /// the oldest matching submission value.
    fn in_flight_frames(&self, surface_id: Option<u64>) -> (usize, Option<u64>) {
        let mut count = 0usize;
        let mut oldest = None;
        for f in &self.frames {
            if surface_id.is_none_or(|id| f.surface_id == id) {
                count += 1;
                if oldest.is_none() {
                    oldest = Some(f.value);
                }
            }
        }
        (count, oldest)
    }

    #[cfg(test)]
    pub(super) fn clears_state(&self) -> Option<(usize, u32)> {
        self.clears
            .as_ref()
            .map(|c| (std::ptr::from_ref::<MTLCommandBuffer>(&c.cb).addr(), c.passes))
    }

    #[cfg(test)]
    pub(super) fn retire_values(&self) -> Vec<u64> {
        self.retire.iter().map(|p| p.value).collect()
    }
}

impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("State")
            .field("last", &self.last)
            .field("held", &self.held.is_some())
            .field("running", &self.running)
            .finish_non_exhaustive()
    }
}

/// Whether submission `value` is already retired (or signaled with no unretired buffer at or
/// before it).
fn value_retired(value: u64, retired: u64, signaled: u64, oldest_pending: Option<u64>) -> bool {
    value <= retired || (value <= signaled && oldest_pending.is_none_or(|p| value < p))
}

/// `cb`'s error, when it ended with one: the device is lost, whatever the error, as in Dawn and
/// WebGPU ("lose the device"). Work that failed, a buffer the GPU discarded while recovering from a
/// hang included, didn't run, and a GPU that timed out on a queue ignores what it commits after.
fn failed(cb: &MTLCommandBuffer) -> Option<String> {
    if cb.status() != MTLCommandBufferStatus::Error {
        return None;
    }
    Some(cb.error().map_or_else(
        || "a Metal command buffer failed".to_owned(),
        |e| super::error_string(Some(e)),
    ))
}

fn completed(cb: &MTLCommandBuffer) -> bool {
    matches!(
        cb.status(),
        MTLCommandBufferStatus::Completed | MTLCommandBufferStatus::Error
    )
}

impl Shared {
    pub(super) fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock()
    }

    /// An empty keep list, reusing one a retired command buffer emptied and seeding a pooled
    /// `SubmitSlot` when available so shared-texture passes allocate zero slot cells.
    pub(super) fn keep_list(&self) -> Keep {
        let mut keep = self.lock().take_keep(32);
        if keep.spare_slot.is_none()
            && let Some(slot) = self.pool.take_submit_slot()
        {
            keep.seed_slot(slot);
        }
        keep
    }

    /// Empties `keep`, releasing what it held, trims spike-bloated capacities, and saves it for
    /// a later encoder.
    pub(super) fn recycle(&self, mut keep: Keep) {
        keep.clear_for_reuse_with_pool(Some(&self.pool));
        if keep.capacity() == 0 {
            if let Some(slot) = keep.spare_slot.take() {
                self.pool.recycle_submit_slot(slot);
            }
            return;
        }
        let mut st = self.lock();
        if st.spare.len() < SPARE_KEEPS {
            st.spare.push(keep);
        } else if let Some(slot) = keep.spare_slot.take() {
            drop(st);
            self.pool.recycle_submit_slot(slot);
        }
    }

    /// Releases pooled steady-frame scratch and cached submit-slot cells on idle flush or drop.
    pub(super) fn trim_submit_pool(&self) {
        self.pool.trim();
        let mut st = self.lock();
        for keep in &mut st.spare {
            keep.clear_spare_slot();
        }
    }

    /// Records an unknown device loss while holding `st`, releases the lock, and dispatches
    /// loss/pending callbacks when this call transitioned the device into lost state.
    fn fail_locked(&self, mut st: MutexGuard<'_, State>, message: &str) {
        let lost = self.record_lost(&mut st, crate::types::DeviceLostReason::Unknown, message.to_owned());
        drop(st);
        if lost {
            self.dispatch();
        }
    }
}

impl Drop for Shared {
    /// Runs what was recorded and waits for Metal to complete every command buffer before
    /// releasing their resources and the device's own buffers, since command buffers don't
    /// retain what they use.
    fn drop(&mut self) {
        self.trim.unregister();
        let waiter = {
            let mut st = self.lock();
            self.flush_pre_submit(&mut st);
            crate::pace_state::step(&mut st.pace_thread, crate::pace_state::PaceThreadEvent::Close)
        };
        if let Some(waiter) = waiter {
            waiter.close();
        }
        self.wait_cbs_through(u64::MAX);
        self.retire_inner(true, true);
        self.trim_submit_pool();
    }
}
