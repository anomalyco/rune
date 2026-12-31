//! Thread-local scratch pooling for [`ShapeSink`](super::ShapeSink).
//!
//! Keeps all pooled buffers strictly `'static` and clears them before reuse and on return. Active
//! thread trim hooks shrink retained capacity to [`TRIM_POOLED_RINGS`] / [`TRIM_POOLED_POINTS`];
//! thread rest hooks drop the parked scratch to `None` (zero retained scratch-buffer capacity,
//! excluding Android's boxed TLS slot storage in `crates/rune-core/src/tls/bank.rs`).

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicU64, Ordering};

use rune_core::rest_hooks::{register_thread_rest_hook, register_thread_trim_hook};
use rune_core::tls::thread_local;

use crate::clip::ClipRegion;
use crate::morph::{MAX_POOLED_POINTS, MAX_POOLED_SUBPATHS, clear_and_cap_vec};

/// Active group-opacity frame tracked by [`ShapeSink`](super::ShapeSink).
#[derive(Clone, Copy, Debug)]
pub(super) struct GroupFrame {
    /// Accumulated opacity passed to `VectorSink::begin_group`.
    pub(super) accum: f32,
    /// Product of `local` opacities of all currently open isolated groups (including this one).
    pub(super) isolated_accum: f32,
    /// This group's own local opacity (`accum / parent_accum`).
    pub(super) local: f32,
    /// Index of the emitted `Op::BeginGroup` in `Shape::ops` when `isolated` is `true`.
    pub(super) op_start: usize,
    /// Whether this group pushed an `Op::BeginGroup`.
    pub(super) isolated: bool,
}

/// Maximum clip stack slots and recycled clip rings retained in steady state.
pub(super) const MAX_POOLED_RINGS: usize = MAX_POOLED_SUBPATHS;

/// Maximum clip stack slots and recycled clip rings kept warm after an active thread trim hook.
pub(super) const TRIM_POOLED_RINGS: usize = 8;

/// Maximum vertices kept warm per point buffer after an active thread trim hook.
pub(super) const TRIM_POOLED_POINTS: usize = 128;

/// Returns `ring` (cleared) to `spare_rings` when `spare_rings` has room below
/// [`MAX_POOLED_RINGS`] and `ring`'s capacity fits within `1..=MAX_POOLED_POINTS`; empty and
/// oversized buffers are dropped immediately so large clip polygons do not linger.
#[inline]
pub(crate) fn recycle_ring(mut ring: Vec<[f32; 2]>, spare_rings: &mut Vec<Vec<[f32; 2]>>) {
    let cap = ring.capacity();
    if cap == 0 || cap > MAX_POOLED_POINTS || spare_rings.len() >= MAX_POOLED_RINGS {
        return;
    }
    ring.clear();
    spare_rings.push(ring);
}

#[inline]
fn shrink_vec_to_cap<T>(vec: &mut Vec<T>, max_cap: usize) -> usize {
    if vec.capacity() > max_cap {
        vec.shrink_to(max_cap);
        if vec.capacity() > max_cap {
            *vec = Vec::new();
        }
    }
    vec.capacity()
}

#[inline]
fn clear_and_cap_ret<T>(vec: &mut Vec<T>, max_cap: usize) -> usize {
    clear_and_cap_vec(vec, max_cap);
    vec.capacity()
}

/// Per-thread scratch storage reused across [`ShapeSink`](super::ShapeSink) instances.
#[derive(Default)]
pub(super) struct SinkScratch {
    pub(super) clips: Vec<Option<ClipRegion>>,
    pub(super) groups: Vec<GroupFrame>,
    pub(super) spare_rings: Vec<Vec<[f32; 2]>>,
    pub(super) clip_a: Vec<[f32; 2]>,
    pub(super) clip_b: Vec<[f32; 2]>,
    pub(super) run_scratch: Vec<[f32; 2]>,
    pub(super) rect_pts: Vec<[f32; 2]>,
}

impl SinkScratch {
    /// Clears all buffers, recycles any leftover convex rings from `clips` into `spare_rings`, and
    /// caps retained allocations to `(max_rings, max_points)`. Returns `true` if any capacity
    /// remains.
    pub(super) fn clear_and_cap(&mut self, max_rings: usize, max_points: usize) -> bool {
        self.spare_rings
            .retain_mut(|ring| clear_and_cap_ret(ring, max_points) > 0);
        self.spare_rings.truncate(max_rings);
        for region in self.clips.drain(..).flatten() {
            if let Some(mut ring) = region.into_ring()
                && self.spare_rings.len() < max_rings
                && clear_and_cap_ret(&mut ring, max_points) > 0
            {
                self.spare_rings.push(ring);
            }
        }
        let kept = clear_and_cap_ret(&mut self.clips, max_rings)
            | clear_and_cap_ret(&mut self.groups, max_rings)
            | clear_and_cap_ret(&mut self.clip_a, max_points)
            | clear_and_cap_ret(&mut self.clip_b, max_points)
            | clear_and_cap_ret(&mut self.run_scratch, max_points)
            | clear_and_cap_ret(&mut self.rect_pts, max_points)
            | shrink_vec_to_cap(&mut self.spare_rings, max_rings);
        kept > 0
    }
}

#[cfg(not(target_arch = "wasm32"))]
static NEXT_THREAD_ID: AtomicU64 = AtomicU64::new(1);

thread_local! {
    pub(super) static SINK_SCRATCH: RefCell<Option<SinkScratch>> = const { RefCell::new(None) };
    pub(super) static SINK_REST_EPOCH: Cell<u64> = const { Cell::new(0) };
    pub(super) static SINK_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
    #[cfg(not(target_arch = "wasm32"))]
    static SINK_THREAD_ID: Cell<u64> = const { Cell::new(0) };
}

fn take_parked() -> Option<SinkScratch> {
    SINK_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten()
}

fn park_scratch(scratch: SinkScratch, expected_epoch: u64) {
    let stale = expected_epoch.wrapping_add(1);
    let mut incoming = Some(scratch);
    SINK_SCRATCH
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut()
                && slot.is_none()
                && SINK_REST_EPOCH.try_with(Cell::get).unwrap_or(stale) == expected_epoch
            {
                *slot = incoming.take();
            }
        })
        .ok();
    drop(incoming);
}

pub(super) fn trim_sink_scratch() {
    let epoch = SINK_REST_EPOCH
        .try_with(|e| {
            let next = e.get().wrapping_add(1);
            e.set(next);
            next
        })
        .ok();
    let Some(mut scratch) = take_parked() else {
        return;
    };
    if let Some(epoch) = epoch
        && scratch.clear_and_cap(TRIM_POOLED_RINGS, TRIM_POOLED_POINTS)
    {
        park_scratch(scratch, epoch);
    }
}

pub(super) fn release_sink_scratch() {
    SINK_REST_EPOCH
        .try_with(|e| e.set(e.get().wrapping_add(1)))
        .ok();
    drop(take_parked());
}

#[cold]
#[inline(never)]
fn register_hooks() {
    register_thread_trim_hook(trim_sink_scratch);
    register_thread_rest_hook(release_sink_scratch);
}

/// RAII checkout guard carrying the per-checkout `rest_epoch` so buffers taken before a trim or
/// rest (or active during an unwind) are discarded on drop instead of repopulating the slot.
/// Kept as a dedicated field on [`ShapeSink`](super::ShapeSink) so `ShapeSink` itself needs no
/// `Drop` impl and non-scratch fields remain freely movable.
pub(super) struct SinkScratchGuard {
    pub(super) scratch: SinkScratch,
    rest_epoch: u64,
    #[cfg(not(target_arch = "wasm32"))]
    origin_thread: u64,
}

impl SinkScratchGuard {
    pub(super) fn checkout() -> Self {
        if !SINK_HOOKS_REGISTERED
            .try_with(|flag| flag.replace(true))
            .unwrap_or(true)
        {
            register_hooks();
        }
        #[cfg(not(target_arch = "wasm32"))]
        let origin_thread = SINK_THREAD_ID
            .try_with(|id| {
                let cur = id.get();
                if cur != 0 {
                    cur
                } else {
                    let next = NEXT_THREAD_ID.fetch_add(1, Ordering::Relaxed);
                    id.set(next);
                    next
                }
            })
            .unwrap_or(0);
        let rest_epoch = SINK_REST_EPOCH.try_with(Cell::get).unwrap_or(0);
        let scratch = match take_parked() {
            Some(mut parked) => {
                parked.clear_and_cap(MAX_POOLED_RINGS, MAX_POOLED_POINTS);
                parked
            }
            None => SinkScratch::default(),
        };
        Self {
            scratch,
            rest_epoch,
            #[cfg(not(target_arch = "wasm32"))]
            origin_thread,
        }
    }
}

impl Drop for SinkScratchGuard {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.origin_thread == 0
            || SINK_THREAD_ID.try_with(Cell::get).ok() != Some(self.origin_thread)
        {
            return;
        }
        let stale = self.rest_epoch.wrapping_add(1);
        if SINK_REST_EPOCH.try_with(Cell::get).unwrap_or(stale) != self.rest_epoch {
            return;
        }
        let mut scratch = std::mem::take(&mut self.scratch);
        if scratch.clear_and_cap(MAX_POOLED_RINGS, MAX_POOLED_POINTS) {
            park_scratch(scratch, self.rest_epoch);
        }
    }
}
