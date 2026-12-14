//! Thread-local allocation pools for transient `El` tree builds:
//!
//! - Size-classed `Vec<El>` child buffers (`cap <= 4`, `<= 8`, `<= 16`, `<= 64`, `<= 256`, bounded
//!   by `MAX_CHILDREN_POOL_BYTES = 40 MiB`),
//! - Two oversized `large_children` `Vec<El>` slots (`cap > 256`, bounded by
//!   `MAX_LARGE_CHILDREN_POOL_BYTES = 16 MiB`, avoiding OS `VirtualAlloc`/`mmap` churn on large
//!   flat lists such as `col().children(50k)`),
//! - Uniquely-owned `SharedBox<TextSpec>` (`Rc<TextSpec>`) allocations (bounded by
//!   `MAX_TEXT_SPEC_POOL_LEN = 131_072`),
//! - Exact-length non-secure `TextStr` byte buffers (`1..=96` bytes, bounded by
//!   `MAX_EXACT_STR_POOL_BYTES = 6 MiB`), and
//! - Uniquely-owned `Cold<Handlers>` (`Rc<Handlers>`) allocations (bounded by
//!   `MAX_HANDLERS_POOL_LEN = 16_384`).
//!
//! Every inner payload (`Vec<El>` elements, `TextSpec` fields, and `Handlers` closures /
//! `HandlersRare`) is cleared strictly **outside** any TLS `RefCell` borrow so nested `Drop`s can
//! never re-enter `EL_POOL`. Shared `Rc`s (`strong_count > 1 || weak_count > 0`) and redacted /
//! secure `TextSpec`s are never mutated or parked. Retained pool bytes are tracked live on
//! `procwatch::Gauge::heap("rune.el.pool")`, trimmed to a warm floor via
//! `register_thread_trim_hook`, and drained cleanly to `0 B` on idle `rest()` via
//! `register_thread_rest_hook`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::cold::{Cold, Empty, SharedBox};
use crate::el::{El, Handlers, TextSpec, TextStr};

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

/// Maximum combined heap bytes retained across all size-classed `Vec<El>` child buffers (`40 MiB`,
/// covering 50k-row eager rebuilds with zero `malloc`/`free` churn; trimmed to
/// `TRIM_KEEP_CHILDREN_PER_BUCKET` on active trim and drained to `0 B` on idle `rest()`).
pub(crate) const MAX_CHILDREN_POOL_BYTES: usize = 40 << 20;

/// Number of oversized `Vec<El>` slots (`cap > 256`) kept warm across active rebuilds.
const MAX_LARGE_CHILDREN_SLOTS: usize = 2;

/// Maximum combined heap bytes retained across parked `large_children` buffers (`16 MiB`).
pub(crate) const MAX_LARGE_CHILDREN_POOL_BYTES: usize = 16 << 20;

/// Maximum recycled `Rc<TextSpec>` allocations retained in the thread-local pool (~17 MiB on
/// 64-bit, matching `NodeExtraPool`'s 131,072-slot cap so 50k-row × 2-text-leaf rebuilds recycle
/// every text spec with zero `malloc`/`free`; drained to `0 B` on idle `rest()`).
const MAX_TEXT_SPEC_POOL_LEN: usize = 131_072;

/// Maximum recycled `Rc<Handlers>` allocations retained in the thread-local pool (~2.4 MiB on
/// 64-bit, covering interactive row rebuilds without `malloc`/`free`).
const MAX_HANDLERS_POOL_LEN: usize = 16_384;

/// Maximum exact UTF-8 byte length pooled for non-secure `TextStr::Owned` heap buffers.
pub(crate) const MAX_EXACT_STR_BUF_LEN: usize = 96;

/// Maximum combined heap bytes (payload + `Vec<u8>` bucket-entry metadata) retained across parked
/// exact-length `TextStr` byte buffers (`6 MiB`).
pub(crate) const MAX_EXACT_STR_POOL_BYTES: usize = 6 << 20;

/// Maximum parked exact-length `TextStr` buffers per byte-length bucket.
const MAX_EXACT_STR_PER_LEN: usize = 65_536;

/// Per-entry `Vec<u8>` header metadata stored inside each `exact_str_bufs` bucket (`24 B` on 64-bit).
const EXACT_STR_SLOT_BYTES: usize = std::mem::size_of::<Vec<u8>>();

/// Warm floor kept per bucket / sub-pool on active `trim_unused` (`register_thread_trim_hook`).
const TRIM_KEEP_CHILDREN_PER_BUCKET: usize = 64;
const TRIM_KEEP_TEXT_SPECS: usize = 64;
const TRIM_KEEP_HANDLERS: usize = 64;
const TRIM_KEEP_STR_BUFS_PER_LEN: usize = 16;

/// Estimated allocation size of one `Rc<TextSpec>` (`RcInner`: strong + weak counters + value).
const TEXT_SPEC_RC_BYTES: usize =
    std::mem::size_of::<TextSpec>() + 2 * std::mem::size_of::<usize>();

/// Estimated allocation size of one `Rc<Handlers>` (`RcInner`: strong + weak counters + value).
const HANDLERS_RC_BYTES: usize =
    std::mem::size_of::<Handlers>() + 2 * std::mem::size_of::<usize>();

#[inline]
const fn bucket_for_cap(cap: usize) -> Option<usize> {
    if cap == 0 || cap > MAX_CHILDREN_CAP {
        None
    } else if cap <= BUCKET_CAPS[0] {
        Some(0)
    } else if cap <= BUCKET_CAPS[1] {
        Some(1)
    } else if cap <= BUCKET_CAPS[2] {
        Some(2)
    } else if cap <= BUCKET_CAPS[3] {
        Some(3)
    } else {
        Some(4)
    }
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
            lease: procwatch::Lease::empty(&EL_POOL_GAUGE),
        }
    }

    #[inline]
    fn retained_bytes(&self) -> usize {
        let mut bucket_vec_bytes = 0usize;
        for b in &self.children {
            bucket_vec_bytes = bucket_vec_bytes
                .saturating_add(b.capacity().saturating_mul(std::mem::size_of::<Vec<El>>()));
        }
        let mut str_bucket_vec_bytes = 0usize;
        for b in &self.exact_str_bufs {
            str_bucket_vec_bytes = str_bucket_vec_bytes
                .saturating_add(b.capacity().saturating_mul(EXACT_STR_SLOT_BYTES));
        }
        let text_bytes = self
            .text_specs
            .len()
            .saturating_mul(TEXT_SPEC_RC_BYTES)
            .saturating_add(
                self.text_specs
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Rc<TextSpec>>()),
            );
        let handlers_bytes = self
            .handlers
            .len()
            .saturating_mul(HANDLERS_RC_BYTES)
            .saturating_add(
                self.handlers
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Rc<Handlers>>()),
            );
        self.children_buf_bytes
            .saturating_add(bucket_vec_bytes)
            .saturating_add(self.large_children_buf_bytes)
            .saturating_add(text_bytes)
            .saturating_add(handlers_bytes)
            .saturating_add(self.exact_str_buf_bytes)
            .saturating_add(str_bucket_vec_bytes)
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
    fn park_children(&mut self, children: Vec<El>) -> Option<Vec<El>> {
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
        self.children[idx].push(children);
        self.sync_gauge();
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
    fn park_large_children(&mut self, children: Vec<El>) -> Option<Vec<El>> {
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
                    self.sync_gauge();
                    return None;
                }
            }
        }
        // Replace the smallest existing slot only if the incoming buffer is strictly larger and
        // fits within the 16 MiB budget after eviction.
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
            self.sync_gauge();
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
    fn park_exact_str_buf(&mut self, len: usize, buf: Vec<u8>) -> Option<Vec<u8>> {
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
        bucket.push(buf);
        self.sync_gauge();
        None
    }
}

thread_local! {
    static EL_POOL: RefCell<ElPool> = const { RefCell::new(ElPool::new()) };
    static REST_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
    #[cfg(test)]
    static CHILDREN_POOL_HITS: Cell<u64> = const { Cell::new(0) };
    #[cfg(test)]
    static CHILDREN_POOL_MISSES: Cell<u64> = const { Cell::new(0) };
    #[cfg(test)]
    static LARGE_CHILDREN_POOL_HITS: Cell<u64> = const { Cell::new(0) };
    #[cfg(test)]
    static LARGE_CHILDREN_POOL_MISSES: Cell<u64> = const { Cell::new(0) };
    #[cfg(test)]
    static TEXT_SPEC_POOL_HITS: Cell<u64> = const { Cell::new(0) };
    #[cfg(test)]
    static TEXT_SPEC_POOL_MISSES: Cell<u64> = const { Cell::new(0) };
    #[cfg(test)]
    static HANDLERS_POOL_HITS: Cell<u64> = const { Cell::new(0) };
    #[cfg(test)]
    static HANDLERS_POOL_MISSES: Cell<u64> = const { Cell::new(0) };
    #[cfg(test)]
    static EXACT_STR_POOL_HITS: Cell<u64> = const { Cell::new(0) };
    #[cfg(test)]
    static EXACT_STR_POOL_MISSES: Cell<u64> = const { Cell::new(0) };
}

fn on_thread_rest_el_pool() {
    clear_pool();
}

fn on_thread_trim_el_pool() {
    trim_pool();
}

#[inline]
fn ensure_rest_hooks_registered() {
    let already = REST_HOOKS_REGISTERED
        .try_with(|c| {
            if c.get() {
                true
            } else {
                c.set(true);
                false
            }
        })
        .unwrap_or(true);
    if !already {
        crate::register_thread_rest_hook(on_thread_rest_el_pool);
        crate::register_thread_trim_hook(on_thread_trim_el_pool);
    }
}

#[inline]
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
        #[cfg(test)]
        if popped.is_some() {
            CHILDREN_POOL_HITS.try_with(|c| c.set(c.get().wrapping_add(1))).ok();
            LARGE_CHILDREN_POOL_HITS.try_with(|c| c.set(c.get().wrapping_add(1))).ok();
        } else {
            LARGE_CHILDREN_POOL_MISSES.try_with(|c| c.set(c.get().wrapping_add(1))).ok();
        }
        return popped.unwrap_or_default();
    }
    let popped = EL_POOL
        .try_with(|cell| cell.try_borrow_mut().ok()?.pop_children(min_cap))
        .ok()
        .flatten();
    #[cfg(test)]
    if popped.is_some() {
        CHILDREN_POOL_HITS
            .try_with(|c| c.set(c.get().wrapping_add(1)))
            .ok();
    } else {
        CHILDREN_POOL_MISSES
            .try_with(|c| c.set(c.get().wrapping_add(1)))
            .ok();
    }
    popped.unwrap_or_default()
}

/// Pushes `child` into `children`, popping a recycled child buffer from `EL_POOL` when
/// transitioning from an empty unallocated `Vec::new()`.
#[inline]
pub(crate) fn push_child(children: &mut Vec<El>, child: El) {
    if children.capacity() == 0 {
        *children = take_children(1);
    }
    children.push(child);
}

/// Extends `children` with `iter`, popping a size-classed or large recycled child buffer from
/// `EL_POOL` when transitioning from an empty unallocated `Vec::new()` to a non-empty buffer.
#[inline]
pub(crate) fn extend_children(children: &mut Vec<El>, iter: impl IntoIterator<Item = El>) {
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

/// Clears `children` strictly outside any TLS borrow and parks its empty backing buffer in
/// `EL_POOL` if its capacity fits the size-classed buckets or `large_children` slots.
#[inline]
pub(crate) fn recycle_children(mut children: Vec<El>) {
    // Drop every child `El` strictly OUTSIDE `EL_POOL`'s RefCell borrow so nested `El::drop`s
    // can safely recycle their own child buffers without re-entrancy panics.
    children.clear();
    let cap = children.capacity();
    if cap == 0 {
        return;
    }
    if cap > MAX_CHILDREN_CAP {
        if cap.saturating_mul(std::mem::size_of::<El>()) > MAX_LARGE_CHILDREN_POOL_BYTES {
            return;
        }
        ensure_rest_hooks_registered();
        let rejected = EL_POOL
            .try_with(|cell| match cell.try_borrow_mut() {
                Ok(mut pool) => pool.park_large_children(children),
                Err(_) => Some(children),
            })
            .ok()
            .flatten();
        drop(rejected);
        return;
    }
    ensure_rest_hooks_registered();
    let rejected = EL_POOL
        .try_with(|cell| match cell.try_borrow_mut() {
            Ok(mut pool) => pool.park_children(children),
            Err(_) => Some(children),
        })
        .ok()
        .flatten();
    drop(rejected);
}

/// Allocates an exact-fit `Box<str>` copying `s`, reusing a parked exact-capacity `Vec<u8>`
/// buffer from `EL_POOL` when `1 <= s.len() <= MAX_EXACT_STR_BUF_LEN`.
#[inline]
pub(crate) fn alloc_exact_boxed_str(s: &str) -> Box<str> {
    let len = s.len();
    if (1..=MAX_EXACT_STR_BUF_LEN).contains(&len) {
        let popped = EL_POOL
            .try_with(|cell| cell.try_borrow_mut().ok()?.pop_exact_str_buf(len))
            .ok()
            .flatten();
        if let Some(mut buf) = popped {
            debug_assert!(buf.is_empty() && buf.capacity() == len);
            #[cfg(test)]
            EXACT_STR_POOL_HITS
                .try_with(|c| c.set(c.get().wrapping_add(1)))
                .ok();
            buf.extend_from_slice(s.as_bytes());
            // `buf.len() == buf.capacity() == len`, so `into_boxed_str()` transfers the exact
            // buffer with zero reallocations.
            return match String::from_utf8(buf) {
                Ok(owned) => owned.into_boxed_str(),
                Err(_) => unreachable!("exact_str_bufs copied from valid &str"),
            };
        }
        #[cfg(test)]
        EXACT_STR_POOL_MISSES
            .try_with(|c| c.set(c.get().wrapping_add(1)))
            .ok();
    }
    Box::from(s)
}

/// Parks a uniquely-owned, non-secure `TextStr::Owned(Box<str>)` buffer (`1..=96` bytes) as a
/// cleared exact-capacity `Vec<u8>` in `EL_POOL`.
#[inline]
fn recycle_text_str(content: TextStr) {
    let TextStr::Owned(b) = content else {
        return;
    };
    let len = b.len();
    if len == 0 || len > MAX_EXACT_STR_BUF_LEN {
        return;
    }
    let mut buf = Vec::from(b.into_boxed_bytes());
    if buf.capacity() != len {
        return;
    }
    buf.clear();
    ensure_rest_hooks_registered();
    let rejected = EL_POOL
        .try_with(|cell| match cell.try_borrow_mut() {
            Ok(mut pool) => pool.park_exact_str_buf(len, buf),
            Err(_) => Some(buf),
        })
        .ok()
        .flatten();
    drop(rejected);
}

#[inline]
fn pop_text_spec_rc() -> Option<Rc<TextSpec>> {
    EL_POOL
        .try_with(|cell| {
            let mut pool = cell.try_borrow_mut().ok()?;
            let rc = pool.text_specs.pop()?;
            pool.sync_gauge();
            Some(rc)
        })
        .ok()
        .flatten()
}

#[inline]
fn can_park_text_spec() -> bool {
    EL_POOL
        .try_with(|cell| {
            cell.try_borrow()
                .is_ok_and(|pool| pool.text_specs.len() < MAX_TEXT_SPEC_POOL_LEN)
        })
        .unwrap_or(false)
}

/// Allocates a [`SharedBox<TextSpec>`] for `text(content)`, reusing a clean pooled `Rc<TextSpec>`
/// in place when available.
#[inline]
pub(crate) fn alloc_text_spec(content: TextStr) -> SharedBox<TextSpec> {
    if let Some(mut rc) = pop_text_spec_rc()
        && let Some(spec) = Rc::get_mut(&mut rc)
    {
        #[cfg(test)]
        TEXT_SPEC_POOL_HITS
            .try_with(|c| c.set(c.get().wrapping_add(1)))
            .ok();
        spec.content = content;
        return SharedBox::from_rc(rc);
    }
    #[cfg(test)]
    TEXT_SPEC_POOL_MISSES
        .try_with(|c| c.set(c.get().wrapping_add(1)))
        .ok();
    SharedBox::from_rc(Rc::new(TextSpec::new(content)))
}

/// Allocates a [`SharedBox<TextSpec>`] initialized to `value`, reusing a pooled `Rc<TextSpec>`
/// when available (used by `positioned_text`).
#[inline]
pub(crate) fn alloc_text_spec_box(value: TextSpec) -> SharedBox<TextSpec> {
    if let Some(mut rc) = pop_text_spec_rc()
        && let Some(spec) = Rc::get_mut(&mut rc)
    {
        #[cfg(test)]
        TEXT_SPEC_POOL_HITS
            .try_with(|c| c.set(c.get().wrapping_add(1)))
            .ok();
        *spec = value;
        return SharedBox::from_rc(rc);
    }
    #[cfg(test)]
    TEXT_SPEC_POOL_MISSES
        .try_with(|c| c.set(c.get().wrapping_add(1)))
        .ok();
    SharedBox::from_rc(Rc::new(value))
}

/// Recycles a uniquely-owned, non-redacted `Rc<TextSpec>` dropped by `El` or `NodeColdSlot`.
///
/// All owned payloads (`TextStr`, `SharedSpans`, `StyleRef`, `Cold<TextCold>`) are extracted or
/// dropped strictly outside any TLS borrow before parking `rc`. Uniquely-owned non-secure
/// `TextStr::Owned` buffers (`1..=96` bytes) are recycled into `exact_str_bufs`.
#[inline]
pub(crate) fn recycle_text_spec_rc(mut rc: Rc<TextSpec>) {
    // Never pool shared `Rc<TextSpec>` (`strong_count > 1 || weak_count > 0`) or redacted/secret
    // specs (so `TextSpec::drop` always zeroizes and frees them immediately).
    if Rc::strong_count(&rc) != 1
        || Rc::weak_count(&rc) != 0
        || rc.redacted
        || rc
            .cold
            .get()
            .is_some_and(|c| c.secure_revealed || c.secure_concealed)
    {
        return;
    }
    let Some(spec) = Rc::get_mut(&mut rc) else {
        return;
    };
    let old_content = std::mem::replace(&mut spec.content, TextStr::EMPTY);
    let can_park_spec = can_park_text_spec();
    if can_park_spec {
        spec.reset_for_pool();
    }
    recycle_text_str(old_content);
    if !can_park_spec {
        return;
    }

    ensure_rest_hooks_registered();
    EL_POOL
        .try_with(|cell| {
            if let Ok(mut pool) = cell.try_borrow_mut()
                && pool.text_specs.len() < MAX_TEXT_SPEC_POOL_LEN
            {
                pool.text_specs.push(rc);
                pool.sync_gauge();
            }
        })
        .ok();
}

#[inline]
fn pop_handlers_rc() -> Option<Rc<Handlers>> {
    EL_POOL
        .try_with(|cell| {
            let mut pool = cell.try_borrow_mut().ok()?;
            let rc = pool.handlers.pop()?;
            pool.sync_gauge();
            Some(rc)
        })
        .ok()
        .flatten()
}

#[inline]
fn can_park_handlers() -> bool {
    EL_POOL
        .try_with(|cell| {
            cell.try_borrow()
                .is_ok_and(|pool| pool.handlers.len() < MAX_HANDLERS_POOL_LEN)
        })
        .unwrap_or(false)
}

/// Allocates an `Rc<Handlers>` initialized to [`Handlers::EMPTY`], reusing a pooled allocation
/// when available.
#[inline]
pub(crate) fn alloc_handlers_rc() -> Rc<Handlers> {
    if let Some(rc) = pop_handlers_rc() {
        #[cfg(test)]
        HANDLERS_POOL_HITS
            .try_with(|c| c.set(c.get().wrapping_add(1)))
            .ok();
        rc
    } else {
        #[cfg(test)]
        HANDLERS_POOL_MISSES
            .try_with(|c| c.set(c.get().wrapping_add(1)))
            .ok();
        Rc::new(Handlers::EMPTY.clone())
    }
}

/// Recycles a uniquely-owned `Rc<Handlers>` dropped by [`Cold<Handlers>`].
///
/// Closures and `Cold<HandlersRare>` are cleared strictly outside any TLS borrow before parking.
#[inline]
pub(crate) fn recycle_handlers_rc(mut rc: Rc<Handlers>) {
    if !can_park_handlers() {
        return;
    }
    let Some(handlers) = Rc::get_mut(&mut rc) else {
        return;
    };
    handlers.reset_to_empty();

    ensure_rest_hooks_registered();
    EL_POOL
        .try_with(|cell| {
            if let Ok(mut pool) = cell.try_borrow_mut()
                && pool.handlers.len() < MAX_HANDLERS_POOL_LEN
            {
                pool.handlers.push(rc);
                pool.sync_gauge();
            }
        })
        .ok();
}

/// Trims excess pooled buffers/boxes on active periodic `trim_unused`, draining `large_children`,
/// keeping a small warm floor on size-classed pools, dropping excess entries outside the TLS
/// borrow, and updating `rune.el.pool`.
pub(crate) fn trim_pool() {
    let drained = EL_POOL
        .try_with(|cell| {
            let mut pool = cell.try_borrow_mut().ok()?;
            let p = &mut *pool;
            let mut drop_children = Vec::new();
            let mut released_bytes = 0usize;
            for bucket in &mut p.children {
                if bucket.len() > TRIM_KEEP_CHILDREN_PER_BUCKET {
                    let excess = bucket.split_off(TRIM_KEEP_CHILDREN_PER_BUCKET);
                    for v in &excess {
                        released_bytes = released_bytes
                            .saturating_add(v.capacity().saturating_mul(std::mem::size_of::<El>()));
                    }
                    drop_children.push(excess);
                }
                if bucket.capacity() > TRIM_KEEP_CHILDREN_PER_BUCKET * 2 {
                    bucket.shrink_to(TRIM_KEEP_CHILDREN_PER_BUCKET);
                }
            }
            p.children_buf_bytes = p.children_buf_bytes.saturating_sub(released_bytes);
            let drop_large = std::mem::replace(
                &mut p.large_children,
                [const { None }; MAX_LARGE_CHILDREN_SLOTS],
            );
            p.large_children_buf_bytes = 0;
            let drop_text = if p.text_specs.len() > TRIM_KEEP_TEXT_SPECS {
                p.text_specs.split_off(TRIM_KEEP_TEXT_SPECS)
            } else {
                Vec::new()
            };
            if p.text_specs.capacity() > TRIM_KEEP_TEXT_SPECS * 2 {
                p.text_specs.shrink_to(TRIM_KEEP_TEXT_SPECS);
            }
            let drop_handlers = if p.handlers.len() > TRIM_KEEP_HANDLERS {
                p.handlers.split_off(TRIM_KEEP_HANDLERS)
            } else {
                Vec::new()
            };
            if p.handlers.capacity() > TRIM_KEEP_HANDLERS * 2 {
                p.handlers.shrink_to(TRIM_KEEP_HANDLERS);
            }
            let mut drop_str_bufs = Vec::new();
            let mut released_str_bytes = 0usize;
            let mut released_str_count = 0usize;
            for bucket in &mut p.exact_str_bufs {
                if bucket.len() > TRIM_KEEP_STR_BUFS_PER_LEN {
                    let excess = bucket.split_off(TRIM_KEEP_STR_BUFS_PER_LEN);
                    released_str_count = released_str_count.saturating_add(excess.len());
                    for v in &excess {
                        released_str_bytes = released_str_bytes.saturating_add(v.capacity());
                    }
                    drop_str_bufs.push(excess);
                }
                if bucket.capacity() > TRIM_KEEP_STR_BUFS_PER_LEN * 2 {
                    bucket.shrink_to(TRIM_KEEP_STR_BUFS_PER_LEN);
                }
            }
            p.exact_str_buf_bytes = p.exact_str_buf_bytes.saturating_sub(released_str_bytes);
            p.exact_str_count = p.exact_str_count.saturating_sub(released_str_count);
            p.sync_gauge();
            Some((drop_children, drop_large, drop_text, drop_handlers, drop_str_bufs))
        })
        .ok()
        .flatten();
    drop(drained);
}

/// Releases every pooled child buffer, `large_children` slot, `Rc<TextSpec>`, `Rc<Handlers>`,
/// and exact-length `TextStr` byte buffer on idle `rest()`, returning `rune.el.pool` to `0 B`.
pub(crate) fn clear_pool() {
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
            p.sync_gauge();
            Some((children, large_children, text_specs, handlers, exact_str_bufs))
        })
        .ok()
        .flatten();
    drop(drained);
}

impl Drop for El {
    #[inline]
    fn drop(&mut self) {
        if let Some(text) = self.text.take() {
            recycle_text_spec_rc(text.into_rc());
        }
        if self.children.capacity() != 0 {
            let children = std::mem::take(&mut self.children);
            recycle_children(children);
        }
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PoolStats {
    pub(crate) children_hits: u64,
    pub(crate) children_misses: u64,
    pub(crate) large_children_hits: u64,
    pub(crate) large_children_misses: u64,
    pub(crate) text_spec_hits: u64,
    pub(crate) text_spec_misses: u64,
    pub(crate) handlers_hits: u64,
    pub(crate) handlers_misses: u64,
    pub(crate) exact_str_hits: u64,
    pub(crate) exact_str_misses: u64,
}

#[cfg(test)]
pub(crate) fn pool_stats() -> PoolStats {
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

#[cfg(test)]
pub(crate) fn reset_pool_stats() {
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

#[cfg(test)]
pub(crate) fn children_pool_len() -> usize {
    EL_POOL
        .try_with(|cell| {
            cell.try_borrow()
                .map_or(0, |p| p.children.iter().map(Vec::len).sum())
        })
        .unwrap_or(0)
}

#[cfg(test)]
pub(crate) fn large_children_pool_len() -> usize {
    EL_POOL
        .try_with(|cell| {
            cell.try_borrow()
                .map_or(0, |p| p.large_children.iter().filter(|s| s.is_some()).count())
        })
        .unwrap_or(0)
}

#[cfg(test)]
pub(crate) fn exact_str_pool_len() -> usize {
    EL_POOL
        .try_with(|cell| {
            cell.try_borrow()
                .map_or(0, |p| p.exact_str_bufs.iter().map(Vec::len).sum())
        })
        .unwrap_or(0)
}

#[cfg(test)]
pub(crate) fn text_spec_pool_len() -> usize {
    EL_POOL
        .try_with(|cell| cell.try_borrow().map_or(0, |p| p.text_specs.len()))
        .unwrap_or(0)
}

#[cfg(test)]
pub(crate) fn handlers_pool_len() -> usize {
    EL_POOL
        .try_with(|cell| cell.try_borrow().map_or(0, |p| p.handlers.len()))
        .unwrap_or(0)
}

#[cfg(test)]
pub(crate) fn pool_bytes() -> usize {
    EL_POOL
        .try_with(|cell| cell.try_borrow().map_or(0, |p| p.retained_bytes()))
        .unwrap_or(0)
}

#[cfg(test)]
pub(crate) fn pool_gauge_bytes() -> usize {
    EL_POOL
        .try_with(|cell| cell.try_borrow().map_or(0, |p| p.lease.bytes()))
        .unwrap_or(0)
}
