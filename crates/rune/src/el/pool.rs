//! Thread-local allocation pools for transient `El` tree builds:
//!
//! - Size-classed `Vec<El>` child buffers (`cap <= 4`, `<= 8`, `<= 16`, `<= 64`, bounded by
//!   `MAX_CHILDREN_POOL_BYTES = 8 MiB`),
//! - Uniquely-owned `SharedBox<TextSpec>` (`Rc<TextSpec>`) allocations (bounded by
//!   `MAX_TEXT_SPEC_POOL_LEN = 65_536`), and
//! - Uniquely-owned `Cold<Handlers>` (`Rc<Handlers>`) allocations (bounded by
//!   `MAX_HANDLERS_POOL_LEN = 16_384`).
//!
//! Every inner payload (`Vec<El>` elements, `TextSpec` fields, and `Handlers` closures /
//! `HandlersRare`) is cleared strictly **outside** any TLS `RefCell` borrow so nested `Drop`s can
//! never re-enter `EL_POOL`. Shared `Rc`s (`strong_count > 1 || weak_count > 0`) and redacted
//! `TextSpec`s are never mutated or parked. Retained pool bytes are tracked live on
//! `procwatch::Gauge::heap("rune.el.pool")` and drained cleanly to `0 B` via
//! `register_thread_rest_hook` / trimmed via `register_thread_trim_hook`.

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

/// Upper capacity limits for the 4 size-classed `Vec<El>` child-buffer buckets.
const BUCKET_CAPS: [usize; 4] = [4, 8, 16, 64];
const MAX_CHILDREN_CAP: usize = BUCKET_CAPS[BUCKET_CAPS.len() - 1];

/// Maximum combined heap bytes retained across all parked `Vec<El>` child buffers (`8 MiB`).
pub(crate) const MAX_CHILDREN_POOL_BYTES: usize = 8 << 20;

/// Maximum recycled `Rc<TextSpec>` allocations retained in the thread-local pool (~8.5 MiB on
/// 64-bit, matching `NodeExtraPool`'s 65,536-slot cap so 50k-row rebuilds recycle every text spec
/// with zero `malloc`/`free`).
const MAX_TEXT_SPEC_POOL_LEN: usize = 65_536;

/// Maximum recycled `Rc<Handlers>` allocations retained in the thread-local pool (~2.4 MiB on
/// 64-bit, covering interactive row rebuilds without `malloc`/`free`).
const MAX_HANDLERS_POOL_LEN: usize = 16_384;

/// Warm floor kept per bucket / sub-pool on active `trim_unused` (`register_thread_trim_hook`).
const TRIM_KEEP_CHILDREN_PER_BUCKET: usize = 64;
const TRIM_KEEP_TEXT_SPECS: usize = 64;
const TRIM_KEEP_HANDLERS: usize = 64;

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
    } else {
        Some(3)
    }
}

struct ElPool {
    children: [Vec<Vec<El>>; 4],
    children_buf_bytes: usize,
    text_specs: Vec<Rc<TextSpec>>,
    text_sentinel: Option<Rc<TextSpec>>,
    handlers: Vec<Rc<Handlers>>,
    lease: procwatch::Lease,
}

impl ElPool {
    const fn new() -> Self {
        Self {
            children: [Vec::new(), Vec::new(), Vec::new(), Vec::new()],
            children_buf_bytes: 0,
            text_specs: Vec::new(),
            text_sentinel: None,
            handlers: Vec::new(),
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
        let text_bytes = self
            .text_specs
            .len()
            .saturating_mul(TEXT_SPEC_RC_BYTES)
            .saturating_add(
                self.text_specs
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Rc<TextSpec>>()),
            )
            .saturating_add(if self.text_sentinel.is_some() { TEXT_SPEC_RC_BYTES } else { 0 });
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
            .saturating_add(text_bytes)
            .saturating_add(handlers_bytes)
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
    fn park_children(&mut self, children: Vec<El>) {
        debug_assert!(children.is_empty());
        let cap = children.capacity();
        let Some(idx) = bucket_for_cap(cap) else {
            return;
        };
        let buf_bytes = cap.saturating_mul(std::mem::size_of::<El>());
        if self.children_buf_bytes.saturating_add(buf_bytes) > MAX_CHILDREN_POOL_BYTES {
            return;
        }
        self.children_buf_bytes = self.children_buf_bytes.saturating_add(buf_bytes);
        self.children[idx].push(children);
        self.sync_gauge();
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
    static TEXT_SPEC_POOL_HITS: Cell<u64> = const { Cell::new(0) };
    #[cfg(test)]
    static TEXT_SPEC_POOL_MISSES: Cell<u64> = const { Cell::new(0) };
    #[cfg(test)]
    static HANDLERS_POOL_HITS: Cell<u64> = const { Cell::new(0) };
    #[cfg(test)]
    static HANDLERS_POOL_MISSES: Cell<u64> = const { Cell::new(0) };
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
    if min_cap == 0 || min_cap > MAX_CHILDREN_CAP {
        return Vec::new();
    }
    let popped = EL_POOL
        .try_with(|cell| cell.try_borrow_mut().ok()?.pop_children(min_cap))
        .ok()
        .flatten();
    if let Some(buf) = popped {
        #[cfg(test)]
        CHILDREN_POOL_HITS
            .try_with(|c| c.set(c.get().wrapping_add(1)))
            .ok();
        buf
    } else {
        #[cfg(test)]
        CHILDREN_POOL_MISSES
            .try_with(|c| c.set(c.get().wrapping_add(1)))
            .ok();
        Vec::new()
    }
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

/// Extends `children` with `iter`, popping a size-classed recycled child buffer from `EL_POOL`
/// when transitioning from an empty unallocated `Vec::new()` to a non-empty buffer.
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
/// `EL_POOL` if its capacity fits the size-classed buckets and byte budget.
#[inline]
pub(crate) fn recycle_children(mut children: Vec<El>) {
    // Drop every child `El` strictly OUTSIDE `EL_POOL`'s RefCell borrow so nested `El::drop`s
    // can safely recycle their own child buffers without re-entrancy panics.
    children.clear();
    let cap = children.capacity();
    if cap == 0 || cap > MAX_CHILDREN_CAP {
        return;
    }
    ensure_rest_hooks_registered();
    EL_POOL
        .try_with(|cell| {
            if let Ok(mut pool) = cell.try_borrow_mut() {
                pool.park_children(children);
            }
        })
        .ok();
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

/// Allocates an `Rc<TextSpec>` initialized to `value`, reusing a pooled `Rc<TextSpec>` when
/// available (backing [`SharedBox::new`] for `positioned_text` and paragraph splits).
#[inline]
pub(crate) fn alloc_text_spec_rc(value: TextSpec) -> Rc<TextSpec> {
    if let Some(mut rc) = pop_text_spec_rc()
        && let Some(spec) = Rc::get_mut(&mut rc)
    {
        #[cfg(test)]
        TEXT_SPEC_POOL_HITS
            .try_with(|c| c.set(c.get().wrapping_add(1)))
            .ok();
        *spec = value;
        return rc;
    }
    #[cfg(test)]
    TEXT_SPEC_POOL_MISSES
        .try_with(|c| c.set(c.get().wrapping_add(1)))
        .ok();
    Rc::new(value)
}

/// Recycles a uniquely-owned, non-redacted `Rc<TextSpec>` dropped by [`SharedBox<TextSpec>`].
///
/// All owned payloads (`TextStr`, `SharedSpans`, `StyleRef`, `Cold<TextCold>`) are dropped
/// strictly outside any TLS borrow before parking `rc` via sentinel swap.
#[inline]
pub(crate) fn recycle_text_spec_rc(rc: &mut Rc<TextSpec>) {
    // Never pool redacted/secret specs: let `TextSpec::drop` zeroize and free them immediately.
    if rc.redacted || !can_park_text_spec() {
        return;
    }
    // Enforce unique ownership (`strong_count == 1 && weak_count == 0`) before mutating.
    let Some(spec) = Rc::get_mut(rc) else {
        return;
    };
    spec.reset_for_pool();

    ensure_rest_hooks_registered();
    EL_POOL
        .try_with(|cell| {
            if let Ok(mut pool) = cell.try_borrow_mut()
                && pool.text_specs.len() < MAX_TEXT_SPEC_POOL_LEN
            {
                let sentinel = Rc::clone(
                    pool.text_sentinel
                        .get_or_insert_with(|| Rc::new(TextSpec::new(TextStr::EMPTY))),
                );
                let recycled = std::mem::replace(rc, sentinel);
                pool.text_specs.push(recycled);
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

/// Trims excess pooled buffers/boxes on active periodic `trim_unused`, dropping excess entries
/// outside the TLS borrow and updating `rune.el.pool`.
pub(crate) fn trim_pool() {
    let drained = EL_POOL
        .try_with(|cell| {
            let mut pool = cell.try_borrow_mut().ok()?;
            let mut drop_children = Vec::new();
            for bucket in &mut pool.children {
                if bucket.len() > TRIM_KEEP_CHILDREN_PER_BUCKET {
                    let excess = bucket.split_off(TRIM_KEEP_CHILDREN_PER_BUCKET);
                    for v in &excess {
                        let b = v.capacity().saturating_mul(std::mem::size_of::<El>());
                        pool.children_buf_bytes = pool.children_buf_bytes.saturating_sub(b);
                    }
                    drop_children.push(excess);
                }
                if bucket.capacity() > TRIM_KEEP_CHILDREN_PER_BUCKET * 2 {
                    bucket.shrink_to(TRIM_KEEP_CHILDREN_PER_BUCKET);
                }
            }
            let drop_text = if pool.text_specs.len() > TRIM_KEEP_TEXT_SPECS {
                pool.text_specs.split_off(TRIM_KEEP_TEXT_SPECS)
            } else {
                Vec::new()
            };
            if pool.text_specs.capacity() > TRIM_KEEP_TEXT_SPECS * 2 {
                pool.text_specs.shrink_to(TRIM_KEEP_TEXT_SPECS);
            }
            let drop_handlers = if pool.handlers.len() > TRIM_KEEP_HANDLERS {
                pool.handlers.split_off(TRIM_KEEP_HANDLERS)
            } else {
                Vec::new()
            };
            if pool.handlers.capacity() > TRIM_KEEP_HANDLERS * 2 {
                pool.handlers.shrink_to(TRIM_KEEP_HANDLERS);
            }
            pool.sync_gauge();
            Some((drop_children, drop_text, drop_handlers))
        })
        .ok()
        .flatten();
    drop(drained);
}

/// Releases every pooled child buffer, `Rc<TextSpec>`, sentinel, and `Rc<Handlers>` on idle
/// `rest()`, returning `rune.el.pool` to `0 B`.
pub(crate) fn clear_pool() {
    let drained = EL_POOL
        .try_with(|cell| {
            let mut pool = cell.try_borrow_mut().ok()?;
            let children = std::mem::replace(
                &mut pool.children,
                [Vec::new(), Vec::new(), Vec::new(), Vec::new()],
            );
            pool.children_buf_bytes = 0;
            let text_specs = std::mem::take(&mut pool.text_specs);
            let text_sentinel = pool.text_sentinel.take();
            let handlers = std::mem::take(&mut pool.handlers);
            pool.sync_gauge();
            Some((children, text_specs, text_sentinel, handlers))
        })
        .ok()
        .flatten();
    drop(drained);
}

impl Drop for El {
    #[inline]
    fn drop(&mut self) {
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
    pub(crate) text_spec_hits: u64,
    pub(crate) text_spec_misses: u64,
    pub(crate) handlers_hits: u64,
    pub(crate) handlers_misses: u64,
}

#[cfg(test)]
pub(crate) fn pool_stats() -> PoolStats {
    PoolStats {
        children_hits: CHILDREN_POOL_HITS.try_with(Cell::get).unwrap_or(0),
        children_misses: CHILDREN_POOL_MISSES.try_with(Cell::get).unwrap_or(0),
        text_spec_hits: TEXT_SPEC_POOL_HITS.try_with(Cell::get).unwrap_or(0),
        text_spec_misses: TEXT_SPEC_POOL_MISSES.try_with(Cell::get).unwrap_or(0),
        handlers_hits: HANDLERS_POOL_HITS.try_with(Cell::get).unwrap_or(0),
        handlers_misses: HANDLERS_POOL_MISSES.try_with(Cell::get).unwrap_or(0),
    }
}

#[cfg(test)]
pub(crate) fn reset_pool_stats() {
    CHILDREN_POOL_HITS.try_with(|c| c.set(0)).ok();
    CHILDREN_POOL_MISSES.try_with(|c| c.set(0)).ok();
    TEXT_SPEC_POOL_HITS.try_with(|c| c.set(0)).ok();
    TEXT_SPEC_POOL_MISSES.try_with(|c| c.set(0)).ok();
    HANDLERS_POOL_HITS.try_with(|c| c.set(0)).ok();
    HANDLERS_POOL_MISSES.try_with(|c| c.set(0)).ok();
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
