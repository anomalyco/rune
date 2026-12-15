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
        self.children[idx].push(children);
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
        bucket.push(buf);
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

#[cfg(test)]
#[inline]
fn bump_stat(key: &'static std::thread::LocalKey<Cell<u64>>) {
    key.try_with(|c| c.set(c.get().wrapping_add(1))).ok();
}

#[inline]
fn ensure_rest_hooks_registered() {
    let already = REST_HOOKS_REGISTERED
        .try_with(|c| c.replace(true))
        .unwrap_or(true);
    if !already {
        crate::register_thread_rest_hook(clear_pool);
        crate::register_thread_trim_hook(trim_pool);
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
    #[cfg(test)]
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

#[inline(always)]
fn children_cap_poolable(cap: usize) -> bool {
    cap > 0
        && (cap <= MAX_CHILDREN_CAP
            || cap.saturating_mul(std::mem::size_of::<El>()) <= MAX_LARGE_CHILDREN_POOL_BYTES)
}

#[inline]
fn park_single(vec: Option<Vec<El>>, rc: Option<Rc<TextSpec>>, str_buf: Option<(usize, Vec<u8>)>) {
    if vec.is_none() && rc.is_none() && str_buf.is_none() {
        return;
    }
    ensure_rest_hooks_registered();
    let rejected = EL_POOL
        .try_with(|cell| match cell.try_borrow_mut() {
            Ok(mut pool) => {
                let rv = vec.and_then(|v| pool.park_any_children_no_sync(v));
                let rr = rc.and_then(|r| pool.park_text_spec_no_sync(r));
                let rs = str_buf.and_then(|(l, b)| pool.park_exact_str_buf_no_sync(l, b));
                pool.sync_gauge();
                (rv, rr, rs)
            }
            Err(_) => (vec, rc, str_buf.map(|(_, b)| b)),
        })
        .ok();
    drop(rejected);
}

/// Clears `children` strictly outside any TLS borrow, recursively harvesting uniquely-owned
/// `Rc<TextSpec>`, exact-length `TextStr` buffers, and nested `Vec<El>` buffers before parking the
/// batch under a single `EL_POOL` `try_borrow_mut` + `sync_gauge()`.
#[inline]
pub(crate) fn recycle_children(mut children: Vec<El>) {
    if children.is_empty() {
        park_single(
            children_cap_poolable(children.capacity()).then_some(children),
            None,
            None,
        );
        return;
    }
    // Zero-alloc single-borrow fast path for 1-child leaf wrappers (e.g. reused grid/list cells).
    if children.len() == 1 && children[0].children.capacity() == 0 {
        let mut only = children.pop().unwrap();
        let (rc, str_buf) = only
            .text
            .take()
            .map_or((None, None), |t| harvest_text_spec(t.into_rc()));
        drop(only);
        park_single(
            children_cap_poolable(children.capacity()).then_some(children),
            rc,
            str_buf,
        );
        return;
    }
    recycle_children_batched(children);
}

#[inline(never)]
fn recycle_children_batched(root: Vec<El>) {
    let (mut work, mut bufs, mut specs, mut strs) =
        (Vec::with_capacity(8), Vec::new(), Vec::new(), Vec::new());
    work.push(root);
    while let Some(mut cur) = work.pop() {
        for mut el in cur.drain(..) {
            if let Some(t) = el.text.take() {
                let (rc, sb) = harvest_text_spec(t.into_rc());
                if let Some(r) = rc {
                    specs.push(r);
                }
                if let Some(s) = sb {
                    strs.push(s);
                }
            }
            if el.children.capacity() != 0 {
                let nested = std::mem::take(&mut el.children);
                if !nested.is_empty() {
                    work.push(nested);
                } else if children_cap_poolable(nested.capacity()) {
                    bufs.push(nested);
                }
            }
            drop(el);
        }
        if children_cap_poolable(cur.capacity()) {
            bufs.push(cur);
        }
    }
    if bufs.is_empty() && specs.is_empty() && strs.is_empty() {
        return;
    }
    ensure_rest_hooks_registered();
    let (mut rej_bufs, mut rej_specs, mut rej_strs) = (Vec::new(), Vec::new(), Vec::new());
    EL_POOL
        .try_with(|cell| {
            let Ok(mut pool) = cell.try_borrow_mut() else {
                return;
            };
            for v in bufs.drain(..) {
                if let Some(r) = pool.park_any_children_no_sync(v) {
                    rej_bufs.push(r);
                }
            }
            for r in specs.drain(..) {
                if let Some(rej) = pool.park_text_spec_no_sync(r) {
                    rej_specs.push(rej);
                }
            }
            for (len, b) in strs.drain(..) {
                if let Some(rej) = pool.park_exact_str_buf_no_sync(len, b) {
                    rej_strs.push(rej);
                }
            }
            pool.sync_gauge();
        })
        .ok();
    drop((bufs, specs, strs, rej_bufs, rej_specs, rej_strs));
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
            bump_stat(&EXACT_STR_POOL_HITS);
            buf.extend_from_slice(s.as_bytes());
            return match String::from_utf8(buf) {
                Ok(owned) => owned.into_boxed_str(),
                Err(_) => unreachable!("exact_str_bufs copied from valid &str"),
            };
        }
        #[cfg(test)]
        bump_stat(&EXACT_STR_POOL_MISSES);
    }
    Box::from(s)
}

/// Strips a uniquely-owned, non-redacted, non-secure `Rc<TextSpec>` strictly outside any TLS
/// borrow, returning the reset `Rc<TextSpec>` and any pool-eligible exact-length `TextStr` buffer.
#[inline]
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
fn alloc_text_spec_with(
    init: impl FnOnce(&mut TextSpec),
    fresh: impl FnOnce() -> TextSpec,
) -> SharedBox<TextSpec> {
    if let Some(mut rc) = pop_pooled_rc(|p| p.text_specs.pop())
        && let Some(spec) = Rc::get_mut(&mut rc)
    {
        #[cfg(test)]
        bump_stat(&TEXT_SPEC_POOL_HITS);
        init(spec);
        return SharedBox::from_rc(rc);
    }
    #[cfg(test)]
    bump_stat(&TEXT_SPEC_POOL_MISSES);
    SharedBox::from_rc(Rc::new(fresh()))
}

/// Allocates a [`SharedBox<TextSpec>`] for `text(content)`, reusing a clean pooled `Rc<TextSpec>`
/// in place when available.
#[inline]
pub(crate) fn alloc_text_spec(content: TextStr) -> SharedBox<TextSpec> {
    let mut c = Some(content);
    alloc_text_spec_with(
        |spec| spec.content = c.take().unwrap(),
        || TextSpec::new(c.take().unwrap()),
    )
}

/// Allocates a [`SharedBox<TextSpec>`] initialized to `value`, reusing a pooled `Rc<TextSpec>`
/// when available (used by `positioned_text`).
#[inline]
pub(crate) fn alloc_text_spec_box(value: TextSpec) -> SharedBox<TextSpec> {
    let mut v = Some(value);
    alloc_text_spec_with(|spec| *spec = v.take().unwrap(), || v.take().unwrap())
}

/// Recycles a uniquely-owned, non-redacted `Rc<TextSpec>` dropped by `El` or `NodeColdSlot` under
/// a single `EL_POOL` borrow + `sync_gauge()`, clearing all payloads strictly outside the borrow.
#[inline]
pub(crate) fn recycle_text_spec_rc(rc: Rc<TextSpec>) {
    let (rc, str_buf) = harvest_text_spec(rc);
    park_single(None, rc, str_buf);
}

/// Allocates an `Rc<Handlers>` initialized to [`Handlers::EMPTY`], reusing a pooled allocation
/// when available.
#[inline]
pub(crate) fn alloc_handlers_rc() -> Rc<Handlers> {
    if let Some(rc) = pop_pooled_rc(|p| p.handlers.pop()) {
        #[cfg(test)]
        bump_stat(&HANDLERS_POOL_HITS);
        rc
    } else {
        #[cfg(test)]
        bump_stat(&HANDLERS_POOL_MISSES);
        Rc::new(Handlers::EMPTY.clone())
    }
}

/// Recycles a uniquely-owned `Rc<Handlers>` dropped by [`Cold<Handlers>`] under a single
/// `EL_POOL` borrow, clearing closures and `Cold<HandlersRare>` strictly outside the borrow.
#[inline]
pub(crate) fn recycle_handlers_rc(mut rc: Rc<Handlers>) {
    let Some(handlers) = Rc::get_mut(&mut rc) else {
        return;
    };
    handlers.reset_to_empty();
    ensure_rest_hooks_registered();
    let rejected = EL_POOL
        .try_with(|cell| match cell.try_borrow_mut() {
            Ok(mut pool) if pool.handlers.len() < MAX_HANDLERS_POOL_LEN => {
                pool.handlers.push(rc);
                pool.sync_gauge();
                None
            }
            _ => Some(rc),
        })
        .ok()
        .flatten();
    drop(rejected);
}

/// Trims excess pooled buffers/boxes on active periodic `trim_unused`, draining `large_children`,
/// keeping a small warm floor on size-classed pools, dropping excess entries outside the TLS
/// borrow, and updating `rune.el.pool`.
pub(crate) fn trim_pool() {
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
                let excess = trim_vec(bucket, TRIM_KEEP_CHILDREN_PER_BUCKET);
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
                let excess = trim_vec(bucket, TRIM_KEEP_STR_BUFS_PER_LEN);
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
            cell.try_borrow().map_or(0, |p| {
                p.large_children.iter().filter(|s| s.is_some()).count()
            })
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
