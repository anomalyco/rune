//! Bounded per-worker and caller-local rasterization scratch reuse.
//!
//! Each pool thread (caller slot `0` and workers `1..=workers`) checks out its own
//! [`WorkerScratch`] via a take-and-return [`ScratchGuard`]. Nested or reentrant phases on the
//! same thread safely allocate a fresh scratch when the slot is already checked out, never
//! aliasing or panicking, and every checkout enforces strict capacity bounds on drop and releases
//! memory cleanly on `trim_unused` / `give_back` rest transitions.

use std::ops::{Deref, DerefMut};
use std::sync::Mutex;
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};

use super::glyph::Pow;
use super::segments::{Occluder, Segment};

/// Maximum layer scratch tiles retained per thread between frames (`2 × 32 KiB = 64 KiB`).
const MAX_RETAINED_LAYERS: usize = 2;
/// Maximum layer scratch tiles kept across a periodic soft trim (`trim_unused`).
#[cfg_attr(not(any(target_os = "windows", target_os = "linux", test)), allow(dead_code))]
const SOFT_TRIM_LAYERS: usize = 1;
/// Upper capacity bounds for per-tile vector scratch retained across frames.
const MAX_OCC_CAP: usize = 64;
const MAX_BREAKS_CAP: usize = 128;
const MAX_SEGS_CAP: usize = 64;

/// A layer's target over one tile: premultiplied RGBA as `Rgba16Float` holds it, cleared to
/// zero, and how it blends what's drawn into it.
pub(super) struct Scratch {
    pub(super) px: Vec<[f32; 4]>,
    pub(super) additive: bool,
    /// The plan it draws (`Bins::layers`).
    pub(super) plan: usize,
}

#[inline]
fn clear_bounded<T>(v: &mut Vec<T>, max_cap: usize) {
    v.clear();
    if v.capacity() > max_cap {
        v.shrink_to(max_cap);
    }
}

#[cfg_attr(not(any(target_os = "windows", target_os = "linux", test)), allow(dead_code))]
#[inline]
fn clear_and_release<T>(v: &mut Vec<T>) {
    v.clear();
    if v.capacity() > 0 {
        v.shrink_to_fit();
    }
}

/// Reusable per-thread rasterization buffers kept across tiles, blur phases, and frames.
#[derive(Default)]
pub(super) struct WorkerScratch {
    pub(super) pow: Pow,
    pub(super) layers: Vec<Scratch>,
    pub(super) occ: Vec<Occluder>,
    pub(super) occ_row_mask: Vec<u32>,
    pub(super) active_occ: Vec<usize>,
    pub(super) breaks: Vec<u32>,
    pub(super) segs: Vec<Segment>,
}

impl WorkerScratch {
    /// Clears transient per-tile state and trims any spike past steady-state retention bounds.
    fn reset_after_use(&mut self) {
        if self.layers.len() > MAX_RETAINED_LAYERS {
            self.layers.truncate(MAX_RETAINED_LAYERS);
        }
        if self.layers.capacity() > MAX_RETAINED_LAYERS {
            self.layers.shrink_to(MAX_RETAINED_LAYERS);
        }
        clear_bounded(&mut self.occ, MAX_OCC_CAP);
        clear_bounded(&mut self.occ_row_mask, MAX_OCC_CAP);
        clear_bounded(&mut self.active_occ, MAX_OCC_CAP);
        clear_bounded(&mut self.breaks, MAX_BREAKS_CAP);
        clear_bounded(&mut self.segs, MAX_SEGS_CAP);
    }

    #[cfg_attr(not(any(target_os = "windows", target_os = "linux", test)), allow(dead_code))]
    fn trim_soft(&mut self) {
        if self.layers.len() > SOFT_TRIM_LAYERS {
            self.layers.truncate(SOFT_TRIM_LAYERS);
        }
        if self.layers.capacity() > SOFT_TRIM_LAYERS {
            self.layers.shrink_to(SOFT_TRIM_LAYERS);
        }
        clear_bounded(&mut self.occ, MAX_OCC_CAP);
        clear_bounded(&mut self.occ_row_mask, MAX_OCC_CAP);
        clear_bounded(&mut self.active_occ, MAX_OCC_CAP);
        clear_bounded(&mut self.breaks, MAX_BREAKS_CAP);
        clear_bounded(&mut self.segs, MAX_SEGS_CAP);
    }

    #[cfg_attr(not(any(target_os = "windows", target_os = "linux", test)), allow(dead_code))]
    fn trim_rest(&mut self) {
        clear_and_release(&mut self.layers);
        clear_and_release(&mut self.occ);
        clear_and_release(&mut self.occ_row_mask);
        clear_and_release(&mut self.active_occ);
        clear_and_release(&mut self.breaks);
        clear_and_release(&mut self.segs);
        self.pow.trim_rest();
    }

    #[cfg(test)]
    fn retained_bytes(&self) -> usize {
        let layers_bytes: usize = self
            .layers
            .iter()
            .map(|l| l.px.capacity() * std::mem::size_of::<[f32; 4]>())
            .sum();
        self.pow.retained_bytes()
            + self.layers.capacity() * std::mem::size_of::<Scratch>()
            + layers_bytes
            + self.occ.capacity() * std::mem::size_of::<Occluder>()
            + self.occ_row_mask.capacity() * std::mem::size_of::<u32>()
            + self.active_occ.capacity() * std::mem::size_of::<usize>()
            + self.breaks.capacity() * std::mem::size_of::<u32>()
            + self.segs.capacity() * std::mem::size_of::<Segment>()
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) struct ScratchPoolStats {
    pub(in super::super) slots: usize,
    pub(in super::super) populated: usize,
    pub(in super::super) retained_bytes: usize,
    pub(in super::super) hits: usize,
    pub(in super::super) misses: usize,
}

/// Per-slot scratch bank owned by [`Pool`](super::super::pool::Pool): slot `0` serves the caller
/// thread and slots `1..` serve worker threads, all lazily populated on first paint.
pub(in super::super) struct ScratchPool {
    slots: Vec<Mutex<Option<WorkerScratch>>>,
    #[cfg(test)]
    hits: AtomicUsize,
    #[cfg(test)]
    misses: AtomicUsize,
}

impl ScratchPool {
    /// Creates `threads.max(1)` empty slots without allocating any per-thread scratch buffers
    /// until a thread actually paints.
    pub(in super::super) fn new(threads: usize) -> Self {
        let count = threads.max(1);
        let mut slots = Vec::with_capacity(count);
        for _ in 0..count {
            slots.push(Mutex::new(None));
        }
        Self {
            slots,
            #[cfg(test)]
            hits: AtomicUsize::new(0),
            #[cfg(test)]
            misses: AtomicUsize::new(0),
        }
    }

    /// Checks out `slot`'s scratch buffer, or allocates a fresh one on cold start or reentrant
    /// nesting while `slot` is already checked out.
    pub(super) fn checkout(&self, slot: usize) -> ScratchGuard<'_> {
        let Some(cell) = self.slots.get(slot) else {
            return Self::checkout_detached();
        };
        let taken = cell.lock().unwrap_or_else(|e| e.into_inner()).take();
        let scratch = match taken {
            Some(s) => {
                #[cfg(test)]
                self.hits.fetch_add(1, Ordering::Relaxed);
                s
            }
            None => {
                #[cfg(test)]
                self.misses.fetch_add(1, Ordering::Relaxed);
                WorkerScratch::default()
            }
        };
        ScratchGuard { pool: Some((self, slot)), scratch: Some(scratch) }
    }

    /// Allocates an unpooled scratch guard for one-shot executors (`Spawn`).
    pub(super) fn checkout_detached() -> ScratchGuard<'static> {
        ScratchGuard { pool: None, scratch: Some(WorkerScratch::default()) }
    }

    /// Periodic soft trim during sustained activity: keeps warm gamma tables and at most one
    /// layer tile per thread while trimming spikes.
    #[cfg_attr(not(any(target_os = "windows", target_os = "linux", test)), allow(dead_code))]
    pub(in super::super) fn trim_soft(&self) {
        for cell in &self.slots {
            let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(scratch) = guard.as_mut() {
                scratch.trim_soft();
            }
        }
    }

    /// Releases scratch on window rest: when `all` is true (hidden/minimized), drops every
    /// retained scratch buffer completely; otherwise drops layer tiles and transient vector
    /// capacities and trims gamma caches to their rest cap.
    #[cfg_attr(not(any(target_os = "windows", target_os = "linux", test)), allow(dead_code))]
    pub(in super::super) fn give_back(&self, all: bool) {
        for cell in &self.slots {
            let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
            if all {
                *guard = None;
            } else if let Some(scratch) = guard.as_mut() {
                scratch.trim_rest();
            }
        }
    }

    #[cfg(test)]
    pub(in super::super) fn stats(&self) -> ScratchPoolStats {
        let mut populated = 0usize;
        let mut retained_bytes = 0usize;
        for cell in &self.slots {
            let guard = cell.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(scratch) = guard.as_ref() {
                populated += 1;
                retained_bytes += scratch.retained_bytes();
            }
        }
        ScratchPoolStats {
            slots: self.slots.len(),
            populated,
            retained_bytes,
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
        }
    }
}

/// Take-and-return guard owning one [`WorkerScratch`] for the duration of a raster phase.
pub(super) struct ScratchGuard<'a> {
    pool: Option<(&'a ScratchPool, usize)>,
    scratch: Option<WorkerScratch>,
}

impl Deref for ScratchGuard<'_> {
    type Target = WorkerScratch;

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.scratch.as_ref().expect("ScratchGuard holds scratch until drop")
    }
}

impl DerefMut for ScratchGuard<'_> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.scratch.as_mut().expect("ScratchGuard holds scratch until drop")
    }
}

impl Drop for ScratchGuard<'_> {
    fn drop(&mut self) {
        let Some(mut scratch) = self.scratch.take() else {
            return;
        };
        scratch.reset_after_use();
        if let Some((pool, slot)) = self.pool
            && let Some(cell) = pool.slots.get(slot)
        {
            let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
            if guard.as_ref().is_none_or(|prev| scratch.pow.len() > prev.pow.len()) {
                *guard = Some(scratch);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::TILE_PX;
    use super::*;

    #[test]
    fn scratch_pool_reuses_slots_bounds_spikes_and_releases_on_give_back() {
        let pool = ScratchPool::new(2);
        assert_eq!(pool.stats().populated, 0);
        assert_eq!(pool.stats().retained_bytes, 0);

        // Cold checkout populates slot 0 and allocates a spike of 6 layers and 200 breaks.
        {
            let mut g = pool.checkout(0);
            for _ in 0..6 {
                g.layers.push(Scratch { px: vec![[0.0; 4]; TILE_PX], additive: false, plan: 0 });
            }
            g.breaks.extend(0..200u32);
        }
        assert_eq!(pool.stats().misses, 1);
        assert_eq!(pool.stats().hits, 0);
        assert_eq!(pool.stats().populated, 1);

        // Next checkout hits slot 0 with layers bounded to MAX_RETAINED_LAYERS and breaks cleared.
        {
            let g = pool.checkout(0);
            assert_eq!(g.layers.len(), MAX_RETAINED_LAYERS);
            assert!(g.breaks.is_empty());
            assert!(g.breaks.capacity() <= MAX_BREAKS_CAP);
        }
        assert_eq!(pool.stats().hits, 1);
        assert_eq!(pool.stats().misses, 1);

        // Soft trim caps retained layers to SOFT_TRIM_LAYERS; rest give_back(false) drops layers;
        // hidden give_back(true) releases all retained bytes.
        pool.trim_soft();
        {
            let g = pool.checkout(0);
            assert_eq!(g.layers.len(), SOFT_TRIM_LAYERS);
        }
        pool.give_back(false);
        {
            let g = pool.checkout(0);
            assert_eq!(g.layers.len(), 0);
            assert_eq!(g.layers.capacity(), 0);
        }
        pool.give_back(true);
        assert_eq!(pool.stats().populated, 0);
        assert_eq!(pool.stats().retained_bytes, 0);
    }

    #[test]
    fn scratch_pool_reentrant_and_panic_checkouts_never_alias_or_leak() {
        let pool = ScratchPool::new(2);
        // Nested reentrant checkouts on the same slot get disjoint buffers without panicking.
        {
            let mut outer = pool.checkout(0);
            outer.breaks.push(1);
            {
                let mut inner = pool.checkout(0);
                assert!(inner.breaks.is_empty());
                inner.breaks.push(2);
            }
            assert_eq!(outer.breaks, vec![1]);
        }
        assert_eq!(pool.stats().populated, 1);

        // Unwinding while holding a guard resets and returns the slot cleanly.
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut g = pool.checkout(1);
            g.breaks.extend(0..300u32);
            panic!("simulated worker unwind");
        }));
        assert!(caught.is_err());
        {
            let g = pool.checkout(1);
            assert!(g.breaks.is_empty());
            assert!(g.breaks.capacity() <= MAX_BREAKS_CAP);
        }
    }
}