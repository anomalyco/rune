//! Thread-local scratch pooling for ad-hoc path morphing, trimming, and construction helpers.
//!
//! Keeps all pooled buffers strictly `'static` and clears them before reuse and on return. Active
//! thread trim hooks shrink retained capacity to [`TRIM_POOLED_SUBPATHS`] / [`TRIM_POOLED_POINTS`];
//! thread rest hooks drop the parked scratch to `None` (zero retained scratch-buffer capacity,
//! excluding Android's boxed TLS slot storage).

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};

use rune_core::rest_hooks::{register_thread_rest_hook, register_thread_trim_hook};
use rune_core::tls::thread_local;
use rune_shape::Path;

use super::AlignedSubpath;

/// Maximum subpaths retained per pooled [`Path`] or in the recycled `points` free-list.
pub(crate) const MAX_POOLED_SUBPATHS: usize = 32;

/// Maximum vertices retained per recycled subpath `points` vector, segment table, and trim `ring`.
pub(crate) const MAX_POOLED_POINTS: usize = 1024;

/// Maximum subpaths and free-list entries kept warm after an active thread trim hook fires.
pub(super) const TRIM_POOLED_SUBPATHS: usize = 8;

/// Maximum vertices and segments kept warm per buffer after an active thread trim hook fires.
pub(super) const TRIM_POOLED_POINTS: usize = 128;

/// Reusable scratch buffers passed to [`trim_path_into`](super::trim_path_into).
pub(crate) struct TrimScratch<'a> {
    pub(crate) lengths: &'a mut Vec<f32>,
    pub(crate) ring: &'a mut Vec<[f32; 2]>,
    pub(crate) spare: &'a mut Vec<Vec<[f32; 2]>>,
}

/// Returns `points` (cleared) to `spare` when its capacity is within `1..=MAX_POOLED_POINTS` and
/// `spare` has room below `MAX_POOLED_SUBPATHS`; otherwise drops it.
#[inline]
pub(super) fn recycle_points(mut points: Vec<[f32; 2]>, spare: &mut Vec<Vec<[f32; 2]>>) {
    let cap = points.capacity();
    if cap == 0 || cap > MAX_POOLED_POINTS || spare.len() >= MAX_POOLED_SUBPATHS {
        return;
    }
    points.clear();
    spare.push(points);
}

/// Drains `path.subpaths`, recycling eligible vertex buffers into `spare`.
#[inline]
pub(crate) fn recycle_path(path: &mut Path, spare: &mut Vec<Vec<[f32; 2]>>) {
    for sub in path.subpaths.drain(..) {
        recycle_points(sub.points, spare);
    }
}

/// Drains `aligned`, recycling eligible `from` and `to` vertex buffers into `spare`.
#[inline]
pub(super) fn recycle_aligned(aligned: &mut Vec<AlignedSubpath>, spare: &mut Vec<Vec<[f32; 2]>>) {
    for sub in aligned.drain(..) {
        recycle_points(sub.from, spare);
        recycle_points(sub.to, spare);
    }
}

/// Pops a cleared vertex buffer from `spare` (or allocates a fresh one) with capacity `>= min_cap`.
#[inline]
pub(crate) fn take_points(spare: &mut Vec<Vec<[f32; 2]>>, min_cap: usize) -> Vec<[f32; 2]> {
    let mut points = spare.pop().unwrap_or_default();
    points.clear();
    if points.capacity() < min_cap {
        points.reserve(min_cap);
    }
    points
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
    vec.clear();
    shrink_vec_to_cap(vec, max_cap)
}

/// Clears `vec` and shrinks its allocation to `max_cap` when it exceeds `max_cap`, falling back to
/// `Vec::new()` if the allocator retains more capacity than requested.
#[inline]
pub(crate) fn clear_and_cap_vec<T>(vec: &mut Vec<T>, max_cap: usize) {
    clear_and_cap_ret(vec, max_cap);
}

/// Per-thread scratch storage reused across morph, trim, and primitive path builders.
#[derive(Default)]
pub(super) struct MorphScratch {
    pub(super) lengths: Vec<f32>,
    pub(super) seg_dists: Vec<f32>,
    pub(super) ring: Vec<[f32; 2]>,
    pub(super) spare: Vec<Vec<[f32; 2]>>,
    pub(super) aligned: Vec<AlignedSubpath>,
}

impl MorphScratch {
    /// Clears all buffers, recycles leftover aligned `from`/`to` vectors into `spare`, and caps
    /// retained allocations to `(max_subpaths, max_points)`. Returns `true` if any capacity stays.
    pub(super) fn clear_and_cap(&mut self, max_subpaths: usize, max_points: usize) -> bool {
        self.spare
            .retain_mut(|pts| clear_and_cap_ret(pts, max_points) > 0);
        self.spare.truncate(max_subpaths);
        for sub in self.aligned.drain(..) {
            for mut pts in [sub.from, sub.to] {
                if self.spare.len() < max_subpaths && clear_and_cap_ret(&mut pts, max_points) > 0 {
                    self.spare.push(pts);
                }
            }
        }
        let kept = clear_and_cap_ret(&mut self.lengths, max_subpaths)
            | clear_and_cap_ret(&mut self.seg_dists, max_points)
            | clear_and_cap_ret(&mut self.ring, max_points)
            | clear_and_cap_ret(&mut self.aligned, max_subpaths)
            | shrink_vec_to_cap(&mut self.spare, max_subpaths);
        kept > 0
    }
}

thread_local! {
    pub(super) static MORPH_SCRATCH: RefCell<Option<MorphScratch>> = const { RefCell::new(None) };
    pub(super) static MORPH_REST_EPOCH: Cell<u64> = const { Cell::new(0) };
    pub(super) static MORPH_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn take_parked() -> Option<MorphScratch> {
    MORPH_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten()
}

fn park_scratch(scratch: MorphScratch, expected_epoch: u64) {
    let stale = expected_epoch.wrapping_add(1);
    let mut incoming = Some(scratch);
    MORPH_SCRATCH
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut()
                && slot.is_none()
                && MORPH_REST_EPOCH.try_with(Cell::get).unwrap_or(stale) == expected_epoch
            {
                *slot = incoming.take();
            }
        })
        .ok();
    drop(incoming);
}

pub(super) fn trim_morph_scratch() {
    let epoch = MORPH_REST_EPOCH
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
        && scratch.clear_and_cap(TRIM_POOLED_SUBPATHS, TRIM_POOLED_POINTS)
    {
        park_scratch(scratch, epoch);
    }
}

pub(super) fn release_morph_scratch() {
    MORPH_REST_EPOCH
        .try_with(|e| e.set(e.get().wrapping_add(1)))
        .ok();
    drop(take_parked());
}

#[cold]
#[inline(never)]
fn register_hooks() {
    register_thread_trim_hook(trim_morph_scratch);
    register_thread_rest_hook(release_morph_scratch);
}

/// RAII checkout guard carrying the per-checkout `rest_epoch` so buffers taken before a trim or
/// rest (or active during an unwind) are discarded on drop instead of repopulating the slot.
pub(super) struct MorphScratchGuard {
    pub(super) scratch: MorphScratch,
    rest_epoch: u64,
}

impl MorphScratchGuard {
    pub(super) fn checkout() -> Self {
        if !MORPH_HOOKS_REGISTERED
            .try_with(|flag| flag.replace(true))
            .unwrap_or(true)
        {
            register_hooks();
        }
        let rest_epoch = MORPH_REST_EPOCH.try_with(Cell::get).unwrap_or(0);
        let scratch = match take_parked() {
            Some(mut parked) => {
                parked.clear_and_cap(MAX_POOLED_SUBPATHS, MAX_POOLED_POINTS);
                parked
            }
            None => MorphScratch::default(),
        };
        Self { scratch, rest_epoch }
    }
}

impl Drop for MorphScratchGuard {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        let stale = self.rest_epoch.wrapping_add(1);
        if MORPH_REST_EPOCH.try_with(Cell::get).unwrap_or(stale) != self.rest_epoch {
            return;
        }
        let mut scratch = std::mem::take(&mut self.scratch);
        if scratch.clear_and_cap(MAX_POOLED_SUBPATHS, MAX_POOLED_POINTS) {
            park_scratch(scratch, self.rest_epoch);
        }
    }
}

/// Runs `f` with a cleared [`MorphScratch`] taken from TLS, or a fresh fallback on re-entry,
/// borrow contention, or TLS teardown.
pub(super) fn with_morph_scratch<R>(f: impl FnOnce(&mut MorphScratch) -> R) -> R {
    let mut guard = MorphScratchGuard::checkout();
    let out = f(&mut guard.scratch);
    drop(guard);
    out
}
