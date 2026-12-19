use std::cell::{Cell, RefCell};
use super::NodePath;

#[doc(hidden)]
pub static NODES_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.runtime.nodes");

/// Maximum unmounted path records buffered in the flat byte scratch before falling back to a full
/// `retain` sweep on mass teardown (holds plain bytes + `Rc` data addresses, zero `Rc` refs).
const MAX_RETIRED_PATHS: usize = 2048;
const MAX_RETIRED_BYTES: usize = 64 << 10;

/// Maximum empty `Box<NodeExtra>` allocations retained in the thread-local recycle pool
/// (~5 MiB on 64-bit at `40 B` per box, covering 50k-row × 2-text-leaf rebuilds = 100k text nodes
/// with zero `malloc` / `free` syscalls; drained to `0 B` on idle `rest()`).

/// Flat byte scratch for paths retired during commit-time `old_nodes` teardown. Stores copied
/// UTF-8 bytes + `Rc` data addresses with zero `Rc<str>` / `Weak<str>` retention so unmounted
/// `NodePath`s always drop immediately to `strong_count == 1`.
#[doc(hidden)] pub struct RetiredPathBatch {
    bytes: Vec<u8>,
    spans: Vec<(u32, u32, usize)>,
    #[doc(hidden)] pub overflowed: bool,
}

impl RetiredPathBatch {
    #[inline]
    #[doc(hidden)] pub fn len(&self) -> usize {
        self.spans.len()
    }

    #[inline]
    #[doc(hidden)] pub fn iter(&self) -> impl Iterator<Item = (&str, usize)> {
        self.spans.iter().filter_map(|&(start, end, addr)| {
            let s = std::str::from_utf8(self.bytes.get(start as usize..end as usize)?).ok()?;
            Some((s, addr))
        })
    }
}

struct RetiredPathScratch {
    bytes: Vec<u8>,
    spans: Vec<(u32, u32, usize)>,
    overflowed: bool,
    lease: procwatch::Lease,
}

impl RetiredPathScratch {
    const fn new() -> Self {
        Self {
            bytes: Vec::new(),
            spans: Vec::new(),
            overflowed: false,
            lease: procwatch::Lease::empty(&NODES_GAUGE),
        }
    }

    #[inline]
    fn retained_bytes(&self) -> usize {
        self.bytes
            .capacity()
            .saturating_add(self.spans.capacity().saturating_mul(size_of::<(u32, u32, usize)>()))
    }

    #[inline]
    fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.lease.set(self.retained_bytes());
        }
    }
}


rune_core::tls::thread_local! {
    static RETIRED_PATHS: RefCell<RetiredPathScratch> = const { RefCell::new(RetiredPathScratch::new()) };
    static SUPPRESS_RETIRED_PATHS: Cell<u32> = const { Cell::new(0) };
}

#[cold]
#[inline(never)]
#[doc(hidden)] pub fn record_retired_path(path: &str, addr: usize) {
    if SUPPRESS_RETIRED_PATHS.try_with(Cell::get).unwrap_or(1) != 0 {
        return;
    }
    RETIRED_PATHS
        .try_with(|cell| {
            if let Ok(mut state) = cell.try_borrow_mut()
                && !state.overflowed
            {
                let start = state.bytes.len();
                let end = start.saturating_add(path.len());
                if state.spans.len() < MAX_RETIRED_PATHS
                    && end <= MAX_RETIRED_BYTES
                    && u32::try_from(end).is_ok()
                {
                    let cap_before = (state.bytes.capacity(), state.spans.capacity());
                    state.bytes.extend_from_slice(path.as_bytes());
                    state.spans.push((start as u32, end as u32, addr));
                    if (state.bytes.capacity(), state.spans.capacity()) != cap_before {
                        state.sync_gauge();
                    }
                } else {
                    state.bytes.clear();
                    state.spans.clear();
                    state.overflowed = true;
                }
            }
        })
        .ok();
}


impl NodePath {
    /// Runs `f` with retired-path recording suppressed so `path_ids` removals never re-enqueue
    /// keys being pruned.
    #[doc(hidden)] pub fn without_retired_tracking<R>(f: impl FnOnce() -> R) -> R {
        struct Guard;
        impl Drop for Guard {
            #[inline]
            fn drop(&mut self) {
                SUPPRESS_RETIRED_PATHS
                    .try_with(|c| c.set(c.get().saturating_sub(1)))
                    .ok();
            }
        }
        SUPPRESS_RETIRED_PATHS
            .try_with(|c| c.set(c.get().saturating_add(1)))
            .ok();
        let _guard = Guard;
        f()
    }

    /// Drains the flat retired-path byte scratch into an owned batch (zero `Rc` refs).
    #[doc(hidden)] pub fn take_retired() -> RetiredPathBatch {
        RETIRED_PATHS
            .try_with(|cell| {
                cell.try_borrow_mut().map_or(
                    RetiredPathBatch { bytes: Vec::new(), spans: Vec::new(), overflowed: true },
                    |mut s| {
                        let batch = RetiredPathBatch {
                            bytes: std::mem::take(&mut s.bytes),
                            spans: std::mem::take(&mut s.spans),
                            overflowed: std::mem::take(&mut s.overflowed),
                        };
                        s.sync_gauge();
                        batch
                    },
                )
            })
            .unwrap_or(RetiredPathBatch { bytes: Vec::new(), spans: Vec::new(), overflowed: true })
    }

    /// Returns a drained `RetiredPathBatch`'s empty backing buffers to the scratch so steady
    /// commits avoid re-allocating its byte and span `Vec`s while capping retained capacity.
    #[doc(hidden)] pub fn recycle_retired_batch(mut batch: RetiredPathBatch) {
        batch.bytes.clear();
        batch.spans.clear();
        if batch.bytes.capacity() > MAX_RETIRED_BYTES || batch.spans.capacity() > MAX_RETIRED_PATHS {
            return;
        }
        RETIRED_PATHS
            .try_with(|cell| {
                if let Ok(mut s) = cell.try_borrow_mut()
                    && s.bytes.is_empty()
                    && s.spans.is_empty()
                    && batch.bytes.capacity() >= s.bytes.capacity()
                {
                    s.bytes = batch.bytes;
                    s.spans = batch.spans;
                    s.sync_gauge();
                }
            })
            .ok();
    }

    /// Releases the thread-local retired-path byte buffer on idle `rest()` / `release_hidden()`.
    #[doc(hidden)] pub fn clear_retired() {
        RETIRED_PATHS
            .try_with(|cell| {
                if let Ok(mut s) = cell.try_borrow_mut() {
                    s.bytes = Vec::new();
                    s.spans = Vec::new();
                    s.overflowed = false;
                    s.sync_gauge();
                }
            })
            .ok();
    }
}
