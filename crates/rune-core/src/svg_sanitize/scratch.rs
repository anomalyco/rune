#![forbid(unsafe_code)]
//! Thread-local scratch pooling for [`super::sanitize_svg`].
//!
//! All pooled buffers are strictly `'static` and cleared before reuse and on return. Active trim
//! hooks cap retained capacity at [`ACTIVE_TRIM_BYTES`] / [`ACTIVE_TRIM_ENTRIES`]; thread rest
//! hooks drop the parked scratch to `None` (zero retained scratch-buffer capacity, excluding
//! Android's boxed TLS slot storage in `crate::tls::bank`).

use std::cell::{Cell, RefCell};
use std::ops::Range;

use crate::rest_hooks::{register_thread_rest_hook, register_thread_trim_hook};

use super::TagKind;

/// Steady-state and active-trim capacity caps per pooled `String` (bytes) and `Vec` (entries).
pub(super) const MAX_RETAINED_BYTES: usize = 16 * 1024;
pub(super) const MAX_RETAINED_ENTRIES: usize = 128;
pub(super) const ACTIVE_TRIM_BYTES: usize = 4 * 1024;
pub(super) const ACTIVE_TRIM_ENTRIES: usize = 16;

const _: () = {
    assert!(ACTIVE_TRIM_BYTES <= MAX_RETAINED_BYTES);
    assert!(ACTIVE_TRIM_ENTRIES <= MAX_RETAINED_ENTRIES);
};

/// Active open-element frame stored in [`SanitizeScratch::stack`].
#[derive(Clone, Copy)]
pub(super) struct StackEntry {
    pub(super) name: &'static str,
    pub(super) kind: TagKind,
    pub(super) ctm: [f64; 6],
}

/// Source-backed or entity-decoded attribute value stored inside [`RawAttrBuf`].
#[derive(Clone)]
pub(super) enum RawAttrVal {
    Src(Range<usize>),
    Decoded(Range<usize>),
}

/// Flat reusable buffer holding one opening tag's raw or entity-decoded attribute pairs.
/// Byte ranges index either [`super::scan::Scanner::source`] or `decoded` (`'static` for TLS).
#[derive(Default)]
pub(super) struct RawAttrBuf {
    pub(super) entries: Vec<(Range<usize>, RawAttrVal)>,
    pub(super) decoded: String,
}

impl RawAttrBuf {
    pub(super) fn clear(&mut self) { self.entries.clear(); self.decoded.clear(); }
    pub(super) fn contains_key(&self, src: &str, key: &str) -> bool {
        self.entries.iter().any(|(name, _)| &src[name.start..name.end] == key)
    }
    pub(super) fn iter<'a>(&'a self, src: &'a str) -> impl Iterator<Item = (&'a str, &'a str)> {
        self.entries.iter().map(move |(name, val)| match val {
            RawAttrVal::Src(r) => (&src[name.start..name.end], &src[r.start..r.end]),
            RawAttrVal::Decoded(r) => (&src[name.start..name.end], &self.decoded[r.start..r.end]),
        })
    }
}

/// Flat reusable buffer holding one element's validated canonical `(key, value)` attributes.
/// Values append into one backing `String`; upserts drop overwritten ranges until [`Self::clear`]
/// while preserving first-seen attribute order.
#[derive(Default)]
pub(super) struct AttrBuf {
    entries: Vec<(&'static str, Range<usize>)>,
    buf: String,
}

impl AttrBuf {
    pub(super) fn clear(&mut self) { self.entries.clear(); self.buf.clear(); }
    pub(super) fn is_empty(&self) -> bool { self.entries.is_empty() }
    pub(super) fn remove(&mut self, key: &str) { self.entries.retain(|(k, _)| *k != key); }
    pub(super) fn push(&mut self, key: &'static str, val: &str) { self.push_with(key, |b| b.push_str(val)); }
    pub(super) fn set(&mut self, key: &'static str, val: &str) { self.set_with(key, |b| b.push_str(val)); }
    pub(super) fn push_with(&mut self, key: &'static str, write: impl FnOnce(&mut String)) {
        let start = self.buf.len();
        write(&mut self.buf);
        self.entries.push((key, start..self.buf.len()));
    }
    pub(super) fn set_with(&mut self, key: &'static str, write: impl FnOnce(&mut String)) {
        let start = self.buf.len();
        write(&mut self.buf);
        self.set_range(key, start..self.buf.len());
    }
    pub(super) fn try_push_with<R, E>(&mut self, key: &'static str, write: impl FnOnce(&mut String) -> Result<R, E>) -> Result<R, E> {
        let (ret, range) = self.try_write(write)?;
        self.entries.push((key, range));
        Ok(ret)
    }
    pub(super) fn try_set_with<R, E>(&mut self, key: &'static str, write: impl FnOnce(&mut String) -> Result<R, E>) -> Result<R, E> {
        let (ret, range) = self.try_write(write)?;
        self.set_range(key, range);
        Ok(ret)
    }
    fn try_write<R, E>(
        &mut self,
        write: impl FnOnce(&mut String) -> Result<R, E>,
    ) -> Result<(R, Range<usize>), E> {
        let start = self.buf.len();
        match write(&mut self.buf) {
            Ok(ret) => Ok((ret, start..self.buf.len())),
            Err(err) => { self.buf.truncate(start); Err(err) }
        }
    }
    fn set_range(&mut self, key: &'static str, range: Range<usize>) {
        if let Some((_, slot)) = self.entries.iter_mut().find(|(k, _)| *k == key) { *slot = range; } else { self.entries.push((key, range)); }
    }
    pub(super) fn iter(&self) -> impl Iterator<Item = (&'static str, &str)> {
        self.entries.iter().map(|(k, r)| (*k, &self.buf[r.start..r.end]))
    }
    pub(super) fn get(&self, key: &str) -> Option<&str> {
        self.entries.iter().find(|(k, _)| *k == key).map(|(_, r)| &self.buf[r.start..r.end])
    }
}

/// Reusable validator workspace disjoint from [`RawAttrBuf`] and [`AttrBuf`].
#[derive(Default)]
pub(super) struct WorkScratch {
    pub(super) nums: Vec<f32>,
    pub(super) compact: String,
    pub(super) lower: String,
}

/// Per-thread `'static` scratch buffers reused across [`super::sanitize_svg`] calls.
#[derive(Default)]
pub(super) struct SanitizeScratch {
    pub(super) raw_attrs: RawAttrBuf,
    pub(super) out_attrs: AttrBuf,
    pub(super) stack: Vec<StackEntry>,
    pub(super) work: WorkScratch,
}

impl SanitizeScratch {
    fn clear(&mut self) {
        self.raw_attrs.clear();
        self.out_attrs.clear();
        self.stack.clear();
        self.work.nums.clear();
        self.work.compact.clear();
        self.work.lower.clear();
    }
    fn clear_and_cap(&mut self, max_bytes: usize, max_entries: usize) -> bool {
        let kept = cap_vec(&mut self.raw_attrs.entries, max_entries)
            | cap_string(&mut self.raw_attrs.decoded, max_bytes)
            | cap_vec(&mut self.out_attrs.entries, max_entries)
            | cap_string(&mut self.out_attrs.buf, max_bytes)
            | cap_vec(&mut self.stack, max_entries)
            | cap_vec(&mut self.work.nums, max_entries)
            | cap_string(&mut self.work.compact, max_bytes)
            | cap_string(&mut self.work.lower, max_bytes);
        kept > 0
    }
}

fn cap_vec<T>(vec: &mut Vec<T>, max_cap: usize) -> usize {
    vec.clear();
    if vec.capacity() > max_cap {
        vec.shrink_to(max_cap);
        if vec.capacity() > max_cap { *vec = Vec::new(); }
    }
    vec.capacity()
}

fn cap_string(s: &mut String, max_cap: usize) -> usize {
    s.clear();
    if s.capacity() > max_cap {
        s.shrink_to(max_cap);
        if s.capacity() > max_cap { *s = String::new(); }
    }
    s.capacity()
}

crate::tls::thread_local! {
    pub(super) static SANITIZE_SCRATCH: RefCell<Option<SanitizeScratch>> = const { RefCell::new(None) };
    pub(super) static SANITIZE_REST_EPOCH: Cell<u64> = const { Cell::new(0) };
    static SANITIZE_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn take_parked() -> Option<SanitizeScratch> {
    SANITIZE_SCRATCH.try_with(|c| c.try_borrow_mut().ok().and_then(|mut s| s.take())).ok().flatten()
}

fn park_scratch(scratch: SanitizeScratch, expected_epoch: u64) {
    let stale = expected_epoch.wrapping_add(1);
    let mut incoming = Some(scratch);
    SANITIZE_SCRATCH
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut()
                && slot.is_none()
                && SANITIZE_REST_EPOCH.try_with(Cell::get).unwrap_or(stale) == expected_epoch
            {
                *slot = incoming.take();
            }
        })
        .ok();
    drop(incoming);
}

pub(super) fn trim_sanitize_scratch() {
    let epoch = SANITIZE_REST_EPOCH
        .try_with(|e| { let next = e.get().wrapping_add(1); e.set(next); next })
        .ok();
    let Some(mut scratch) = take_parked() else { return };
    if let Some(epoch) = epoch && scratch.clear_and_cap(ACTIVE_TRIM_BYTES, ACTIVE_TRIM_ENTRIES) {
        park_scratch(scratch, epoch);
    }
}

pub(super) fn release_sanitize_scratch() {
    SANITIZE_REST_EPOCH.try_with(|e| e.set(e.get().wrapping_add(1))).ok();
    drop(take_parked());
}

#[cold]
#[inline(never)]
fn register_hooks() {
    register_thread_trim_hook(trim_sanitize_scratch);
    register_thread_rest_hook(release_sanitize_scratch);
}

/// RAII checkout guard carrying its per-checkout `rest_epoch` so buffers taken before a trim or
/// rest are discarded on drop instead of repopulating TLS.
pub(super) struct SanitizeScratchGuard {
    pub(super) scratch: SanitizeScratch,
    rest_epoch: u64,
}

impl SanitizeScratchGuard {
    pub(super) fn checkout() -> Self {
        if !SANITIZE_HOOKS_REGISTERED.try_with(|f| f.replace(true)).unwrap_or(true) {
            register_hooks();
        }
        let rest_epoch = SANITIZE_REST_EPOCH.try_with(Cell::get).unwrap_or(0);
        let mut scratch = take_parked().unwrap_or_default();
        scratch.clear();
        Self { scratch, rest_epoch }
    }
}

impl Drop for SanitizeScratchGuard {
    fn drop(&mut self) {
        if std::thread::panicking() { return; }
        let stale = self.rest_epoch.wrapping_add(1);
        if SANITIZE_REST_EPOCH.try_with(Cell::get).unwrap_or(stale) != self.rest_epoch { return; }
        let mut scratch = std::mem::take(&mut self.scratch);
        if scratch.clear_and_cap(MAX_RETAINED_BYTES, MAX_RETAINED_ENTRIES) {
            park_scratch(scratch, self.rest_epoch);
        }
    }
}

/// Runs `f` with a cleared [`SanitizeScratch`] from TLS, or a fresh fallback on re-entry/teardown.
pub(super) fn with_sanitize_scratch<R>(f: impl FnOnce(&mut SanitizeScratch) -> R) -> R {
    let mut guard = SanitizeScratchGuard::checkout();
    f(&mut guard.scratch)
}

#[cfg(test)]
impl AttrBuf {
    pub(super) fn capacities(&self) -> (usize, usize) { (self.entries.capacity(), self.buf.capacity()) }
    pub(super) fn reserve_for_test(&mut self, entries: usize, bytes: usize) {
        self.entries.reserve(entries);
        self.buf.reserve(bytes);
    }
    pub(super) fn buf_ptr(&self) -> *const u8 { self.buf.as_ptr() }
}
