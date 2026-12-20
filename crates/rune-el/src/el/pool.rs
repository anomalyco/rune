//! Thread-local allocation pools for transient `El` tree builds:
//!
//! - Size-classed `Vec<El>` child buffers (`cap <= 4`, `<= 8`, `<= 16`, `<= 64`, `<= 256`, bounded
//!   by `MAX_CHILDREN_POOL_BYTES = 8 MiB`),
//! - Two oversized `large_children` `Vec<El>` slots (`cap > 256`, bounded by
//!   `MAX_LARGE_CHILDREN_POOL_BYTES = 4 MiB`, avoiding OS `VirtualAlloc`/`mmap` churn on large
//!   flat lists such as mounted virtual grids),
//! - Uniquely-owned `SharedBox<TextSpec>` (`Rc<TextSpec>`) allocations (bounded by
//!   `MAX_TEXT_SPEC_POOL_LEN = 16_384`),
//! - Exact-length non-secure `TextStr` byte buffers (`1..=96` bytes, bounded by
//!   `MAX_EXACT_STR_POOL_BYTES = 1.5 MiB`), and
//! - Uniquely-owned `Cold<Handlers>` (`Rc<Handlers>`) allocations (bounded by
//!   `MAX_HANDLERS_POOL_LEN = 4_096`).
//!
//! Every inner payload (`Vec<El>` elements, `TextSpec` fields, and `Handlers` closures /
//! `HandlersRare`) is cleared strictly **outside** any TLS `RefCell` borrow so nested `Drop`s can
//! never re-enter `EL_POOL`. Shared `Rc`s (`strong_count > 1 || weak_count > 0`) and redacted /
//! secure `TextSpec`s are never mutated or parked. Retained pool bytes are tracked live on
//! `procwatch::Gauge::heap("rune.el.pool")`, trimmed to a warm floor via
//! `register_thread_trim_hook` (and periodically via `trim_pool_to_live_hint` when retained bytes
//! exceed live-tree headroom), and drained cleanly to `0 B` on idle `rest()` via
//! `register_thread_rest_hook`.

#[cfg(any(test, feature = "test-helpers"))]
use std::cell::Cell;
use std::cell::RefCell;
use std::rc::Rc;

#[cfg(target_pointer_width = "64")]
use crate::cold::Cold;
use crate::cold::{Empty, SharedBox};
use crate::el::{El, Handlers, TextSpec, TextStr};

#[doc(hidden)] pub mod recycle;

#[doc(hidden)] pub use recycle::recycle_children;
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use recycle::{
    max_retained_scratch_bytes, pool_park_borrows, reset_pool_park_borrows, scratch_heap_bytes,
};

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<SharedBox<TextSpec>>() == 8);
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Option<SharedBox<TextSpec>>>() == 8);
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Cold<Handlers>>() == 8);

static EL_POOL_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.el.pool");

/// Upper capacity limits for the 5 size-classed `Vec<El>` child-buffer buckets (including `<= 256`
/// to cover `virtual_rows` mounted windows).
const BUCKET_CAPS: [usize; 5] = [4, 8, 16, 64, 256];
const MAX_CHILDREN_CAP: usize = BUCKET_CAPS[BUCKET_CAPS.len() - 1];

/// Maximum combined heap bytes retained across all size-classed `Vec<El>` child buffers (`8 MiB`;
/// trimmed to `TRIM_KEEP_CHILDREN_PER_BUCKET` on active/adaptive trim and drained to `0 B` on idle
/// `rest()`).
#[doc(hidden)] pub const MAX_CHILDREN_POOL_BYTES: usize = 8 << 20;

/// Number of oversized `Vec<El>` slots (`cap > 256`) kept warm across active rebuilds.
const MAX_LARGE_CHILDREN_SLOTS: usize = 2;

/// Maximum combined heap bytes retained across parked `large_children` buffers (`4 MiB`).
#[doc(hidden)] pub const MAX_LARGE_CHILDREN_POOL_BYTES: usize = 4 << 20;

/// Maximum recycled `Rc<TextSpec>` allocations retained in the thread-local pool (~2.1 MiB on
/// 64-bit including outer `Vec` metadata; drained to `0 B` on idle `rest()`).
#[doc(hidden)] pub const MAX_TEXT_SPEC_POOL_LEN: usize = 16_384;

/// Maximum recycled `Rc<Handlers>` allocations retained in the thread-local pool (~0.6 MiB on
/// 64-bit including outer `Vec` metadata).
#[doc(hidden)] pub const MAX_HANDLERS_POOL_LEN: usize = 4_096;

/// Maximum exact UTF-8 byte length pooled for non-secure `TextStr::Owned` heap buffers.
#[doc(hidden)] pub const MAX_EXACT_STR_BUF_LEN: usize = 96;

/// Maximum combined heap bytes (payload + `Vec<u8>` bucket-entry metadata) retained across parked
/// exact-length `TextStr` byte buffers (`1.5 MiB`).
#[doc(hidden)] pub const MAX_EXACT_STR_POOL_BYTES: usize = 3 << 19;

/// Maximum parked exact-length `TextStr` buffers per byte-length bucket.
const MAX_EXACT_STR_PER_LEN: usize = 65_536;

/// Per-entry `Vec<u8>` header metadata stored inside each `exact_str_bufs` bucket (`24 B` on 64-bit).
const EXACT_STR_SLOT_BYTES: usize = std::mem::size_of::<Vec<u8>>();

/// Warm floor kept per bucket / sub-pool on active `trim_unused` (`register_thread_trim_hook`).
const TRIM_KEEP_CHILDREN_PER_BUCKET: usize = 64;
const TRIM_KEEP_TEXT_SPECS: usize = 64;
const TRIM_KEEP_HANDLERS: usize = 64;
const TRIM_KEEP_STR_BUFS_PER_LEN: usize = 16;

/// Headroom for [`trim_pool_to_live_hint`]: trim when retained bytes exceed
/// `ADAPTIVE_TRIM_NODE_MULTIPLIER * live_nodes * size_of::<El>() + ADAPTIVE_TRIM_BASE_BYTES`.
const ADAPTIVE_TRIM_NODE_MULTIPLIER: usize = 4;
const ADAPTIVE_TRIM_BASE_BYTES: usize = 2 << 20;

/// Estimated allocation size of one `Rc<TextSpec>` (`RcInner`: strong + weak counters + value).
const TEXT_SPEC_RC_BYTES: usize =
    std::mem::size_of::<TextSpec>() + 2 * std::mem::size_of::<usize>();

/// Estimated allocation size of one `Rc<Handlers>` (`RcInner`: strong + weak counters + value).
const HANDLERS_RC_BYTES: usize = std::mem::size_of::<Handlers>() + 2 * std::mem::size_of::<usize>();

#[inline]
const fn bucket_for_cap(cap: usize) -> Option<usize> {
    match cap {
        0 => None,
        1..=4 => Some(0),
        5..=8 => Some(1),
        9..=16 => Some(2),
        17..=64 => Some(3),
        65..=MAX_CHILDREN_CAP => Some(4),
        _ => None,
    }
}

#[inline]
fn update_bucket_meta(bucket_meta_bytes: &mut usize, old_cap: usize, new_cap: usize, elem: usize) {
    *bucket_meta_bytes = bucket_meta_bytes
        .saturating_sub(old_cap.saturating_mul(elem))
        .saturating_add(new_cap.saturating_mul(elem));
}

struct ElPool {
    children: [Vec<Vec<El>>; 5],
    children_buf_bytes: usize,
    large_children: [Option<Vec<El>>; MAX_LARGE_CHILDREN_SLOTS],
    large_children_buf_bytes: usize,
    text_specs: Vec<Rc<TextSpec>>,
    handlers: Vec<Rc<Handlers>>,
    exact_str_bufs: [Vec<Vec<u8>>; MAX_EXACT_STR_BUF_LEN],
    exact_str_buf_bytes: usize,
    exact_str_count: usize,
    /// Incremental byte sum of outer `Vec` capacities across `children` (5) and
    /// `exact_str_bufs` (96) so [`Self::retained_bytes`] stays `O(1)`.
    bucket_meta_bytes: usize,
    hooks_registered: bool,
    lease: procwatch::Lease,
}

impl ElPool {
    const fn new() -> Self {
        Self {
            children: [const { Vec::new() }; 5],
            children_buf_bytes: 0,
            large_children: [const { None }; MAX_LARGE_CHILDREN_SLOTS],
            large_children_buf_bytes: 0,
            text_specs: Vec::new(),
            handlers: Vec::new(),
            exact_str_bufs: [const { Vec::new() }; MAX_EXACT_STR_BUF_LEN],
            exact_str_buf_bytes: 0,
            exact_str_count: 0,
            bucket_meta_bytes: 0,
            hooks_registered: false,
            lease: procwatch::Lease::empty(&EL_POOL_GAUGE),
        }
    }

    #[inline]
    fn take_needs_hook_registration(&mut self) -> bool {
        if self.hooks_registered {
            false
        } else {
            self.hooks_registered = true;
            true
        }
    }

    #[inline]
    fn retained_bytes(&self) -> usize {
        let vec_meta = |caps: usize, elem: usize| caps.saturating_mul(elem);
        let text_b = self
            .text_specs
            .len()
            .saturating_mul(TEXT_SPEC_RC_BYTES)
            .saturating_add(vec_meta(
                self.text_specs.capacity(),
                std::mem::size_of::<Rc<TextSpec>>(),
            ));
        let hand_b = self
            .handlers
            .len()
            .saturating_mul(HANDLERS_RC_BYTES)
            .saturating_add(vec_meta(
                self.handlers.capacity(),
                std::mem::size_of::<Rc<Handlers>>(),
            ));
        self.children_buf_bytes
            .saturating_add(self.bucket_meta_bytes)
            .saturating_add(self.large_children_buf_bytes)
            .saturating_add(text_b)
            .saturating_add(hand_b)
            .saturating_add(self.exact_str_buf_bytes)
            .saturating_add(recycle::scratch_bytes())
    }

    #[cfg(any(test, feature = "test-helpers"))]
    fn recomputed_retained_bytes(&self) -> usize {
        let vec_meta = |caps: usize, elem: usize| caps.saturating_mul(elem);
        let bucket_vec: usize = self
            .children
            .iter()
            .map(|b| vec_meta(b.capacity(), std::mem::size_of::<Vec<El>>()))
            .fold(0, usize::saturating_add);
        let str_vec: usize = self
            .exact_str_bufs
            .iter()
            .map(|b| vec_meta(b.capacity(), EXACT_STR_SLOT_BYTES))
            .fold(0, usize::saturating_add);
        let text_b = self
            .text_specs
            .len()
            .saturating_mul(TEXT_SPEC_RC_BYTES)
            .saturating_add(vec_meta(
                self.text_specs.capacity(),
                std::mem::size_of::<Rc<TextSpec>>(),
            ));
        let hand_b = self
            .handlers
            .len()
            .saturating_mul(HANDLERS_RC_BYTES)
            .saturating_add(vec_meta(
                self.handlers.capacity(),
                std::mem::size_of::<Rc<Handlers>>(),
            ));
        self.children_buf_bytes
            .saturating_add(bucket_vec)
            .saturating_add(self.large_children_buf_bytes)
            .saturating_add(text_b)
            .saturating_add(hand_b)
            .saturating_add(self.exact_str_buf_bytes)
            .saturating_add(str_vec)
            .saturating_add(recycle::scratch_bytes())
    }

    #[inline]
    fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.lease.set(self.retained_bytes());
        }
    }

    #[inline]
    fn pop_children(&mut self, min_cap: usize) -> Option<Vec<El>> {
        let start = bucket_for_cap(min_cap)?;
        if self.children[start]
            .last()
            .is_some_and(|v| v.capacity() >= min_cap)
        {
            let v = self.children[start].pop()?;
            let buf_bytes = v.capacity().saturating_mul(std::mem::size_of::<El>());
            self.children_buf_bytes = self.children_buf_bytes.saturating_sub(buf_bytes);
            self.sync_gauge();
            return Some(v);
        }
        // Only step up one bucket when the target bucket had a smaller exact-cap buffer (e.g.
        // `cap == 2` for a `min_cap == 3` request); never waste a larger bucket on an empty miss.
        let next = start + 1;
        if !self.children[start].is_empty()
            && next < self.children.len()
            && let Some(v) = self.children[next].pop()
        {
            let buf_bytes = v.capacity().saturating_mul(std::mem::size_of::<El>());
            self.children_buf_bytes = self.children_buf_bytes.saturating_sub(buf_bytes);
            self.sync_gauge();
            return Some(v);
        }
        None
    }

    #[inline]
    fn park_children_no_sync(&mut self, children: Vec<El>) -> Option<Vec<El>> {
        debug_assert!(children.is_empty());
        let cap = children.capacity();
        let Some(idx) = bucket_for_cap(cap) else {
            return Some(children);
        };
        let buf_bytes = cap.saturating_mul(std::mem::size_of::<El>());
        if self.children_buf_bytes.saturating_add(buf_bytes) > MAX_CHILDREN_POOL_BYTES {
            return Some(children);
        }
        self.children_buf_bytes = self.children_buf_bytes.saturating_add(buf_bytes);
        let bucket = &mut self.children[idx];
        let old_cap = bucket.capacity();
        bucket.push(children);
        let new_cap = bucket.capacity();
        if new_cap != old_cap {
            update_bucket_meta(
                &mut self.bucket_meta_bytes,
                old_cap,
                new_cap,
                std::mem::size_of::<Vec<El>>(),
            );
        }
        None
    }

    #[inline]
    fn park_any_children_no_sync(&mut self, children: Vec<El>) -> Option<Vec<El>> {
        match children.capacity() {
            0 => None,
            1..=MAX_CHILDREN_CAP => self.park_children_no_sync(children),
            _ => self.park_large_children_no_sync(children),
        }
    }

    #[inline]
    fn park_text_spec_no_sync(&mut self, rc: Rc<TextSpec>) -> Option<Rc<TextSpec>> {
        if self.text_specs.len() >= MAX_TEXT_SPEC_POOL_LEN {
            return Some(rc);
        }
        self.text_specs.push(rc);
        None
    }

    #[inline]
    fn pop_large_children(&mut self, min_cap: usize) -> Option<Vec<El>> {
        let max_cap = min_cap.saturating_mul(4);
        let mut best: Option<(usize, usize)> = None;
        for (i, slot) in self.large_children.iter().enumerate() {
            if let Some(v) = slot {
                let cap = v.capacity();
                if cap >= min_cap && cap <= max_cap && best.is_none_or(|(_, bc)| cap < bc) {
                    best = Some((i, cap));
                }
            }
        }
        let (idx, cap) = best?;
        let v = self.large_children[idx].take()?;
        let buf_bytes = cap.saturating_mul(std::mem::size_of::<El>());
        self.large_children_buf_bytes = self.large_children_buf_bytes.saturating_sub(buf_bytes);
        self.sync_gauge();
        Some(v)
    }

    #[inline]
    fn park_large_children_no_sync(&mut self, children: Vec<El>) -> Option<Vec<El>> {
        debug_assert!(children.is_empty());
        let cap = children.capacity();
        let buf_bytes = cap.saturating_mul(std::mem::size_of::<El>());
        if buf_bytes > MAX_LARGE_CHILDREN_POOL_BYTES {
            return Some(children);
        }
        if self.large_children_buf_bytes.saturating_add(buf_bytes) <= MAX_LARGE_CHILDREN_POOL_BYTES
        {
            for slot in &mut self.large_children {
                if slot.is_none() {
                    *slot = Some(children);
                    self.large_children_buf_bytes =
                        self.large_children_buf_bytes.saturating_add(buf_bytes);
                    return None;
                }
            }
        }
        // Replace the smallest existing slot only if the incoming buffer is strictly larger and
        // fits within the 4 MiB budget after eviction.
        let mut evict: Option<(usize, usize)> = None;
        for (i, slot) in self.large_children.iter().enumerate() {
            if let Some(v) = slot {
                let existing_cap = v.capacity();
                let existing_bytes = existing_cap.saturating_mul(std::mem::size_of::<El>());
                if existing_cap < cap
                    && self
                        .large_children_buf_bytes
                        .saturating_sub(existing_bytes)
                        .saturating_add(buf_bytes)
                        <= MAX_LARGE_CHILDREN_POOL_BYTES
                    && evict.is_none_or(|(_, bc)| existing_cap < bc)
                {
                    evict = Some((i, existing_cap));
                }
            }
        }
        if let Some((idx, existing_cap)) = evict {
            let existing_bytes = existing_cap.saturating_mul(std::mem::size_of::<El>());
            let old = self.large_children[idx].replace(children);
            self.large_children_buf_bytes = self
                .large_children_buf_bytes
                .saturating_sub(existing_bytes)
                .saturating_add(buf_bytes);
            return old;
        }
        Some(children)
    }

    #[inline]
    fn pop_exact_str_buf(&mut self, len: usize) -> Option<Vec<u8>> {
        debug_assert!((1..=MAX_EXACT_STR_BUF_LEN).contains(&len));
        let buf = self.exact_str_bufs[len - 1].pop()?;
        self.exact_str_buf_bytes = self.exact_str_buf_bytes.saturating_sub(buf.capacity());
        self.exact_str_count = self.exact_str_count.saturating_sub(1);
        self.sync_gauge();
        Some(buf)
    }

    #[inline]
    fn park_exact_str_buf_no_sync(&mut self, len: usize, buf: Vec<u8>) -> Option<Vec<u8>> {
        debug_assert!((1..=MAX_EXACT_STR_BUF_LEN).contains(&len));
        debug_assert!(buf.is_empty() && buf.capacity() == len);
        let bucket = &mut self.exact_str_bufs[len - 1];
        let used = self
            .exact_str_buf_bytes
            .saturating_add(self.exact_str_count.saturating_mul(EXACT_STR_SLOT_BYTES));
        let entry_bytes = len.saturating_add(EXACT_STR_SLOT_BYTES);
        if bucket.len() >= MAX_EXACT_STR_PER_LEN
            || used.saturating_add(entry_bytes) > MAX_EXACT_STR_POOL_BYTES
        {
            return Some(buf);
        }
        self.exact_str_buf_bytes = self.exact_str_buf_bytes.saturating_add(len);
        self.exact_str_count = self.exact_str_count.saturating_add(1);
        let old_cap = bucket.capacity();
        bucket.push(buf);
        let new_cap = bucket.capacity();
        if new_cap != old_cap {
            update_bucket_meta(
                &mut self.bucket_meta_bytes,
                old_cap,
                new_cap,
                EXACT_STR_SLOT_BYTES,
            );
        }
        None
    }
}

rune_core::tls::thread_local! {
    static EL_POOL: RefCell<ElPool> = const { RefCell::new(ElPool::new()) };
    #[cfg(any(test, feature = "test-helpers"))]
    static CHILDREN_POOL_HITS: Cell<u64> = const { Cell::new(0) };
    #[cfg(any(test, feature = "test-helpers"))]
    static CHILDREN_POOL_MISSES: Cell<u64> = const { Cell::new(0) };
    #[cfg(any(test, feature = "test-helpers"))]
    static LARGE_CHILDREN_POOL_HITS: Cell<u64> = const { Cell::new(0) };
    #[cfg(any(test, feature = "test-helpers"))]
    static LARGE_CHILDREN_POOL_MISSES: Cell<u64> = const { Cell::new(0) };
    #[cfg(any(test, feature = "test-helpers"))]
    static TEXT_SPEC_POOL_HITS: Cell<u64> = const { Cell::new(0) };
    #[cfg(any(test, feature = "test-helpers"))]
    static TEXT_SPEC_POOL_MISSES: Cell<u64> = const { Cell::new(0) };
    #[cfg(any(test, feature = "test-helpers"))]
    static HANDLERS_POOL_HITS: Cell<u64> = const { Cell::new(0) };
    #[cfg(any(test, feature = "test-helpers"))]
    static HANDLERS_POOL_MISSES: Cell<u64> = const { Cell::new(0) };
    #[cfg(any(test, feature = "test-helpers"))]
    static EXACT_STR_POOL_HITS: Cell<u64> = const { Cell::new(0) };
    #[cfg(any(test, feature = "test-helpers"))]
    static EXACT_STR_POOL_MISSES: Cell<u64> = const { Cell::new(0) };
}

#[cfg(any(test, feature = "test-helpers"))]
#[inline]
fn bump_stat(key: &'static rune_core::tls::LocalKey<Cell<u64>>) {
    key.try_with(|c| c.set(c.get().wrapping_add(1))).ok();
}

#[cold]
#[inline(never)]
fn register_rest_hooks_cold() {
    rune_core::rest_hooks::register_thread_rest_hook(clear_pool);
    rune_core::rest_hooks::register_thread_trim_hook(trim_pool);
}

fn take_children(min_cap: usize) -> Vec<El> {
    if min_cap == 0 {
        return Vec::new();
    }
    if min_cap > MAX_CHILDREN_CAP {
        if min_cap.saturating_mul(std::mem::size_of::<El>()) > MAX_LARGE_CHILDREN_POOL_BYTES {
            return Vec::new();
        }
        let popped = EL_POOL
            .try_with(|cell| cell.try_borrow_mut().ok()?.pop_large_children(min_cap))
            .ok()
            .flatten();
        #[cfg(any(test, feature = "test-helpers"))]
        if popped.is_some() {
            bump_stat(&CHILDREN_POOL_HITS);
            bump_stat(&LARGE_CHILDREN_POOL_HITS);
        } else {
            bump_stat(&LARGE_CHILDREN_POOL_MISSES);
        }
        return popped.unwrap_or_default();
    }
    let popped = EL_POOL
        .try_with(|cell| cell.try_borrow_mut().ok()?.pop_children(min_cap))
        .ok()
        .flatten();
    #[cfg(any(test, feature = "test-helpers"))]
    bump_stat(if popped.is_some() {
        &CHILDREN_POOL_HITS
    } else {
        &CHILDREN_POOL_MISSES
    });
    popped.unwrap_or_default()
}

/// Pushes `child` into `children`, popping a recycled child buffer from `EL_POOL` when
/// transitioning from an empty unallocated `Vec::new()`.
#[inline]
#[doc(hidden)] pub fn push_child(children: &mut Vec<El>, child: El) {
    if children.capacity() == 0 {
        *children = take_children(1);
    }
    children.push(child);
}

/// Extends `children` with `iter`, popping a size-classed or large recycled child buffer from
/// `EL_POOL` when transitioning from an empty unallocated `Vec::new()` to a non-empty buffer.
#[inline]
#[doc(hidden)] pub fn extend_children(children: &mut Vec<El>, iter: impl IntoIterator<Item = El>) {
    let mut iter = iter.into_iter();
    if children.capacity() == 0 {
        let (lower, upper) = iter.size_hint();
        if lower > 0 {
            *children = take_children(lower);
        } else if upper != Some(0) {
            if let Some(first) = iter.next() {
                let min_cap = upper.map_or(1, |u| u.max(1));
                *children = take_children(min_cap);
                children.push(first);
            } else {
                return;
            }
        }
    }
    children.extend(iter);
}

impl El {
    /// Ensures `self.children` can hold at least `additional` more elements, popping a
    /// size-classed or large recycled buffer from `EL_POOL` when transitioning from an empty
    /// unallocated `Vec::new()` (matching [`extend_children`]).
    #[inline]
    #[doc(hidden)] pub fn reserve_children_pooled(&mut self, additional: usize) {
        if additional == 0 {
            return;
        }
        if self.children.capacity() == 0 {
            self.children = take_children(additional);
        }
        self.children.reserve(additional);
    }
}

#[inline(always)]
fn children_cap_poolable(cap: usize) -> bool {
    cap > 0
        && (cap <= MAX_CHILDREN_CAP
            || cap.saturating_mul(std::mem::size_of::<El>()) <= MAX_LARGE_CHILDREN_POOL_BYTES)
}



/// Allocates an exact-fit `Box<str>` copying `s`, reusing a parked exact-capacity `Vec<u8>`
/// buffer from `EL_POOL` when `1 <= s.len() <= MAX_EXACT_STR_BUF_LEN`.
#[doc(hidden)] pub fn alloc_exact_boxed_str(s: &str) -> Box<str> {
    let len = s.len();
    if (1..=MAX_EXACT_STR_BUF_LEN).contains(&len) {
        let popped = EL_POOL
            .try_with(|cell| cell.try_borrow_mut().ok()?.pop_exact_str_buf(len))
            .ok()
            .flatten();
        if let Some(mut buf) = popped {
            debug_assert!(buf.is_empty() && buf.capacity() == len);
            #[cfg(any(test, feature = "test-helpers"))]
            bump_stat(&EXACT_STR_POOL_HITS);
            buf.extend_from_slice(s.as_bytes());
            return match String::from_utf8(buf) {
                Ok(owned) => owned.into_boxed_str(),
                Err(_) => unreachable!("exact_str_bufs copied from valid &str"),
            };
        }
        #[cfg(any(test, feature = "test-helpers"))]
        bump_stat(&EXACT_STR_POOL_MISSES);
    }
    Box::from(s)
}

/// Strips a uniquely-owned, non-redacted, non-secure `Rc<TextSpec>` strictly outside any TLS
/// borrow, returning the reset `Rc<TextSpec>` and any pool-eligible exact-length `TextStr` buffer.
fn harvest_text_spec(mut rc: Rc<TextSpec>) -> (Option<Rc<TextSpec>>, Option<(usize, Vec<u8>)>) {
    if Rc::strong_count(&rc) != 1
        || Rc::weak_count(&rc) != 0
        || rc.redacted
        || rc
            .cold
            .get()
            .is_some_and(|c| c.secure_revealed || c.secure_concealed)
    {
        return (None, None);
    }
    let Some(spec) = Rc::get_mut(&mut rc) else {
        return (None, None);
    };
    let old_content = std::mem::replace(&mut spec.content, TextStr::EMPTY);
    spec.reset_for_pool();
    let str_buf = match old_content {
        TextStr::Owned(b) if (1..=MAX_EXACT_STR_BUF_LEN).contains(&b.len()) => {
            let len = b.len();
            let mut buf = Vec::from(b.into_boxed_bytes());
            if buf.capacity() == len {
                buf.clear();
                Some((len, buf))
            } else {
                None
            }
        }
        _ => None,
    };
    (Some(rc), str_buf)
}

#[inline]
fn pop_pooled_rc<T>(pop: impl FnOnce(&mut ElPool) -> Option<Rc<T>>) -> Option<Rc<T>> {
    EL_POOL
        .try_with(|cell| {
            let mut pool = cell.try_borrow_mut().ok()?;
            let rc = pop(&mut pool)?;
            pool.sync_gauge();
            Some(rc)
        })
        .ok()
        .flatten()
}

#[inline]
fn alloc_text_spec_with<T>(
    arg: T,
    init: impl FnOnce(&mut TextSpec, T),
    fresh: impl FnOnce(T) -> TextSpec,
) -> SharedBox<TextSpec> {
    if let Some(mut rc) = pop_pooled_rc(|p| p.text_specs.pop())
        && let Some(spec) = Rc::get_mut(&mut rc)
    {
        #[cfg(any(test, feature = "test-helpers"))]
        bump_stat(&TEXT_SPEC_POOL_HITS);
        init(spec, arg);
        return SharedBox::from_rc(rc);
    }
    #[cfg(any(test, feature = "test-helpers"))]
    bump_stat(&TEXT_SPEC_POOL_MISSES);
    SharedBox::from_rc(Rc::new(fresh(arg)))
}

/// Allocates a [`SharedBox<TextSpec>`] for `text(content)`, reusing a clean pooled `Rc<TextSpec>`
/// in place when available.
#[inline]
#[doc(hidden)] pub fn alloc_text_spec(content: TextStr) -> SharedBox<TextSpec> {
    alloc_text_spec_with(content, |spec, c| spec.content = c, TextSpec::new)
}

/// Allocates a [`SharedBox<TextSpec>`] initialized to `value`, reusing a pooled `Rc<TextSpec>`
/// when available (used by `positioned_text`).
#[inline]
#[doc(hidden)] pub fn alloc_text_spec_box(value: TextSpec) -> SharedBox<TextSpec> {
    alloc_text_spec_with(value, |spec, v| *spec = v, |v| v)
}

/// Recycles a uniquely-owned, non-redacted `Rc<TextSpec>` dropped by `El` or `NodeColdSlot` under
/// a single `EL_POOL` borrow + `sync_gauge()`, clearing all payloads strictly outside the borrow.
#[doc(hidden)] pub fn recycle_text_spec_rc(rc: Rc<TextSpec>) {
    let (mut rc, mut str_buf) = harvest_text_spec(rc);
    if rc.is_none() && str_buf.is_none() {
        return;
    }
    let mut specs = [rc.take()];
    let mut strs = [str_buf.take()];
    let s_slice = if specs[0].is_some() { &mut specs[..1] } else { &mut specs[..0] };
    let b_slice = if strs[0].is_some() { &mut strs[..1] } else { &mut strs[..0] };
    recycle::park_leaf_batch(None, s_slice, b_slice);
}

/// Allocates an `Rc<Handlers>` initialized to [`Handlers::EMPTY`], reusing a pooled allocation
/// when available.
#[doc(hidden)] pub fn alloc_handlers_rc() -> Rc<Handlers> {
    if let Some(rc) = pop_pooled_rc(|p| p.handlers.pop()) {
        #[cfg(any(test, feature = "test-helpers"))]
        bump_stat(&HANDLERS_POOL_HITS);
        rc
    } else {
        #[cfg(any(test, feature = "test-helpers"))]
        bump_stat(&HANDLERS_POOL_MISSES);
        Rc::new(Handlers::EMPTY.clone())
    }
}

/// Recycles a uniquely-owned `Rc<Handlers>` dropped by [`Cold<Handlers>`] under a single
/// `EL_POOL` borrow, clearing closures and `Cold<HandlersRare>` strictly outside the borrow.
#[doc(hidden)] pub fn recycle_handlers_rc(mut rc: Rc<Handlers>) {
    let Some(handlers) = Rc::get_mut(&mut rc) else {
        return;
    };
    handlers.reset_to_empty();
    let mut need_hooks = false;
    let rejected = EL_POOL
        .try_with(|cell| match cell.try_borrow_mut() {
            Ok(mut pool) => {
                #[cfg(any(test, feature = "test-helpers"))]
                recycle::bump_park_borrows();
                need_hooks = pool.take_needs_hook_registration();
                if pool.handlers.len() < MAX_HANDLERS_POOL_LEN {
                    pool.handlers.push(rc);
                    pool.sync_gauge();
                    None
                } else {
                    Some(rc)
                }
            }
            Err(_) => Some(rc),
        })
        .ok()
        .flatten();
    drop(rejected);
    if need_hooks {
        register_rest_hooks_cold();
    }
}

#[inline]
fn sync_pool_gauge() {
    EL_POOL
        .try_with(|cell| {
            if let Ok(mut pool) = cell.try_borrow_mut() {
                pool.sync_gauge();
            }
        })
        .ok();
}

/// Trims excess pooled buffers/boxes on active periodic `trim_unused`, draining `large_children`,
/// keeping a small warm floor on size-classed pools, dropping excess entries outside the TLS
/// borrow, and updating `rune.el.pool`.
#[doc(hidden)] pub fn trim_pool() {
    recycle::clear_scratch();
    let drained = EL_POOL
        .try_with(|cell| {
            let mut pool = cell.try_borrow_mut().ok()?;
            let p = &mut *pool;
            fn trim_vec<T>(v: &mut Vec<T>, keep: usize) -> Vec<T> {
                let excess = if v.len() > keep {
                    v.split_off(keep)
                } else {
                    Vec::new()
                };
                if v.capacity() > keep * 2 {
                    v.shrink_to(keep);
                }
                excess
            }
            let (mut drop_children, mut released_bytes) = (Vec::new(), 0usize);
            for bucket in &mut p.children {
                let old_cap = bucket.capacity();
                let excess = trim_vec(bucket, TRIM_KEEP_CHILDREN_PER_BUCKET);
                let new_cap = bucket.capacity();
                if new_cap != old_cap {
                    update_bucket_meta(
                        &mut p.bucket_meta_bytes,
                        old_cap,
                        new_cap,
                        std::mem::size_of::<Vec<El>>(),
                    );
                }
                if !excess.is_empty() {
                    released_bytes = excess.iter().fold(released_bytes, |acc, v| {
                        acc.saturating_add(v.capacity().saturating_mul(std::mem::size_of::<El>()))
                    });
                    drop_children.push(excess);
                }
            }
            p.children_buf_bytes = p.children_buf_bytes.saturating_sub(released_bytes);
            let drop_large = std::mem::replace(
                &mut p.large_children,
                [const { None }; MAX_LARGE_CHILDREN_SLOTS],
            );
            p.large_children_buf_bytes = 0;
            let drop_text = trim_vec(&mut p.text_specs, TRIM_KEEP_TEXT_SPECS);
            let drop_handlers = trim_vec(&mut p.handlers, TRIM_KEEP_HANDLERS);
            let (mut drop_str_bufs, mut released_str_bytes, mut released_str_count) =
                (Vec::new(), 0usize, 0usize);
            for bucket in &mut p.exact_str_bufs {
                let old_cap = bucket.capacity();
                let excess = trim_vec(bucket, TRIM_KEEP_STR_BUFS_PER_LEN);
                let new_cap = bucket.capacity();
                if new_cap != old_cap {
                    update_bucket_meta(
                        &mut p.bucket_meta_bytes,
                        old_cap,
                        new_cap,
                        EXACT_STR_SLOT_BYTES,
                    );
                }
                if !excess.is_empty() {
                    released_str_count = released_str_count.saturating_add(excess.len());
                    released_str_bytes = excess.iter().fold(released_str_bytes, |acc, v| {
                        acc.saturating_add(v.capacity())
                    });
                    drop_str_bufs.push(excess);
                }
            }
            p.exact_str_buf_bytes = p.exact_str_buf_bytes.saturating_sub(released_str_bytes);
            p.exact_str_count = p.exact_str_count.saturating_sub(released_str_count);
            p.sync_gauge();
            Some((
                drop_children,
                drop_large,
                drop_text,
                drop_handlers,
                drop_str_bufs,
            ))
        })
        .ok()
        .flatten();
    drop(drained);
}

/// Trims excess pooled buffers when retained `EL_POOL` bytes (including batched recycle scratch)
/// exceed `4 * live_nodes * size_of::<El>() + 2 MiB`.
///
/// Called periodically from `RuntimeCore::commit` so transient spikes shed back down to the
/// `TRIM_KEEP_*` warm floors without waiting for idle `rest()`. Performs zero allocations and zero
/// mutations when `retained_bytes()` is at or below the threshold, and delegates to [`trim_pool`]
/// so every evicted buffer is dropped strictly outside `EL_POOL`'s `RefCell` borrow and
/// `rune.el.pool` stays synced.
#[inline]
#[doc(hidden)] pub fn trim_pool_to_live_hint(live_nodes: usize) {
    let threshold = live_nodes
        .saturating_mul(std::mem::size_of::<El>())
        .saturating_mul(ADAPTIVE_TRIM_NODE_MULTIPLIER)
        .saturating_add(ADAPTIVE_TRIM_BASE_BYTES);
    let needs_trim = EL_POOL
        .try_with(|cell| {
            cell.try_borrow()
                .is_ok_and(|pool| pool.retained_bytes() > threshold)
        })
        .unwrap_or(false);
    if needs_trim {
        trim_pool();
    }
}

/// Releases every pooled child buffer, `large_children` slot, `Rc<TextSpec>`, `Rc<Handlers>`,
/// and exact-length `TextStr` byte buffer on idle `rest()`, returning `rune.el.pool` to `0 B`.
#[doc(hidden)] pub fn clear_pool() {
    recycle::clear_scratch();
    let drained = EL_POOL
        .try_with(|cell| {
            let mut pool = cell.try_borrow_mut().ok()?;
            let p = &mut *pool;
            let children = std::mem::replace(&mut p.children, [const { Vec::new() }; 5]);
            p.children_buf_bytes = 0;
            let large_children = std::mem::replace(
                &mut p.large_children,
                [const { None }; MAX_LARGE_CHILDREN_SLOTS],
            );
            p.large_children_buf_bytes = 0;
            let text_specs = std::mem::take(&mut p.text_specs);
            let handlers = std::mem::take(&mut p.handlers);
            let exact_str_bufs = std::mem::replace(
                &mut p.exact_str_bufs,
                [const { Vec::new() }; MAX_EXACT_STR_BUF_LEN],
            );
            p.exact_str_buf_bytes = 0;
            p.exact_str_count = 0;
            p.bucket_meta_bytes = 0;
            p.sync_gauge();
            Some((
                children,
                large_children,
                text_specs,
                handlers,
                exact_str_bufs,
            ))
        })
        .ok()
        .flatten();
    drop(drained);
}

impl Drop for El {
    #[inline]
    fn drop(&mut self) {
        recycle::drop_el(self);
    }
}

#[cfg(any(test, feature = "test-helpers"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct PoolStats {
    pub children_hits: u64,
    #[doc(hidden)] pub children_misses: u64,
    pub large_children_hits: u64,
    #[doc(hidden)] pub large_children_misses: u64,
    pub text_spec_hits: u64,
    #[doc(hidden)] pub text_spec_misses: u64,
    pub handlers_hits: u64,
    #[doc(hidden)] pub handlers_misses: u64,
    pub exact_str_hits: u64,
    #[doc(hidden)] pub exact_str_misses: u64,
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn pool_stats() -> PoolStats {
    PoolStats {
        children_hits: CHILDREN_POOL_HITS.try_with(Cell::get).unwrap_or(0),
        children_misses: CHILDREN_POOL_MISSES.try_with(Cell::get).unwrap_or(0),
        large_children_hits: LARGE_CHILDREN_POOL_HITS.try_with(Cell::get).unwrap_or(0),
        large_children_misses: LARGE_CHILDREN_POOL_MISSES.try_with(Cell::get).unwrap_or(0),
        text_spec_hits: TEXT_SPEC_POOL_HITS.try_with(Cell::get).unwrap_or(0),
        text_spec_misses: TEXT_SPEC_POOL_MISSES.try_with(Cell::get).unwrap_or(0),
        handlers_hits: HANDLERS_POOL_HITS.try_with(Cell::get).unwrap_or(0),
        handlers_misses: HANDLERS_POOL_MISSES.try_with(Cell::get).unwrap_or(0),
        exact_str_hits: EXACT_STR_POOL_HITS.try_with(Cell::get).unwrap_or(0),
        exact_str_misses: EXACT_STR_POOL_MISSES.try_with(Cell::get).unwrap_or(0),
    }
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn reset_pool_stats() {
    CHILDREN_POOL_HITS.try_with(|c| c.set(0)).ok();
    CHILDREN_POOL_MISSES.try_with(|c| c.set(0)).ok();
    LARGE_CHILDREN_POOL_HITS.try_with(|c| c.set(0)).ok();
    LARGE_CHILDREN_POOL_MISSES.try_with(|c| c.set(0)).ok();
    TEXT_SPEC_POOL_HITS.try_with(|c| c.set(0)).ok();
    TEXT_SPEC_POOL_MISSES.try_with(|c| c.set(0)).ok();
    HANDLERS_POOL_HITS.try_with(|c| c.set(0)).ok();
    HANDLERS_POOL_MISSES.try_with(|c| c.set(0)).ok();
    EXACT_STR_POOL_HITS.try_with(|c| c.set(0)).ok();
    EXACT_STR_POOL_MISSES.try_with(|c| c.set(0)).ok();
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn children_pool_len() -> usize {
    EL_POOL
        .try_with(|cell| {
            cell.try_borrow()
                .map_or(0, |p| p.children.iter().map(Vec::len).sum())
        })
        .unwrap_or(0)
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn large_children_pool_len() -> usize {
    EL_POOL
        .try_with(|cell| {
            cell.try_borrow().map_or(0, |p| {
                p.large_children.iter().filter(|s| s.is_some()).count()
            })
        })
        .unwrap_or(0)
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn exact_str_pool_len() -> usize {
    EL_POOL
        .try_with(|cell| {
            cell.try_borrow()
                .map_or(0, |p| p.exact_str_bufs.iter().map(Vec::len).sum())
        })
        .unwrap_or(0)
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn text_spec_pool_len() -> usize {
    EL_POOL
        .try_with(|cell| cell.try_borrow().map_or(0, |p| p.text_specs.len()))
        .unwrap_or(0)
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn handlers_pool_len() -> usize {
    EL_POOL
        .try_with(|cell| cell.try_borrow().map_or(0, |p| p.handlers.len()))
        .unwrap_or(0)
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn pool_bytes() -> usize {
    EL_POOL
        .try_with(|cell| cell.try_borrow().map_or(0, |p| p.retained_bytes()))
        .unwrap_or(0)
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn recomputed_pool_bytes() -> usize {
    EL_POOL
        .try_with(|cell| cell.try_borrow().map_or(0, |p| p.recomputed_retained_bytes()))
        .unwrap_or(0)
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn pool_gauge_bytes() -> usize {
    EL_POOL
        .try_with(|cell| cell.try_borrow().map_or(0, |p| p.lease.bytes()))
        .unwrap_or(0)
}
