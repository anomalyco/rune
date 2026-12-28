#![forbid(unsafe_code)]
//! Thread-local scratch pooling for [`super::parse_html_with`].
//!
//! All pooled buffers are strictly `'static` and cleared before reuse and on return. Steady-state
//! return caps each vector at [`MAX_RETAINED_CAP`], active trim hooks cap retained capacity at
//! [`ACTIVE_TRIM_CAP`], and thread rest hooks drop the parked scratch to `None` (zero retained
//! scratch-buffer capacity, excluding Android's boxed TLS slot storage in
//! `rune_core::tls::bank`).

use std::borrow::Borrow;
use std::cell::{Cell, RefCell};
use std::hash::{Hash, Hasher};

use rune_core::rest_hooks::{register_thread_rest_hook, register_thread_trim_hook};
use rune_core::tls::thread_local;

use super::KnownTag;
use super::marks::TagMarks;
use crate::Mark;
use crate::html::{ListKind, WhiteSpace};

/// Lowercased HTML tag name with inline storage for ASCII names up to 16 bytes.
///
/// `PartialEq` and `Hash` delegate to [`Self::as_str`] so `Borrow<str>` lookups on
/// `HashMap<TagName, usize>` stay consistent with `str`.
#[derive(Clone, Eq)]
pub(super) enum TagName {
    Inline([u8; 16], u8),
    Heap(String),
}

impl TagName {
    pub(super) fn new_lower(raw: &str) -> Self {
        if raw.len() <= 16 && raw.is_ascii() {
            let mut buf = [0u8; 16];
            for (dst, &src) in buf.iter_mut().zip(raw.as_bytes()) { *dst = src.to_ascii_lowercase(); }
            Self::Inline(buf, raw.len() as u8)
        } else {
            Self::Heap(raw.to_ascii_lowercase())
        }
    }

    pub(super) fn as_str(&self) -> &str {
        match self {
            Self::Inline(buf, len) => std::str::from_utf8(&buf[..usize::from(*len)]).unwrap_or(""),
            Self::Heap(s) => s.as_str(),
        }
    }
}

impl PartialEq for TagName {
    fn eq(&self, other: &Self) -> bool { self.as_str() == other.as_str() }
}

impl Hash for TagName {
    fn hash<H: Hasher>(&self, state: &mut H) { self.as_str().hash(state); }
}

impl Borrow<str> for TagName {
    fn borrow(&self) -> &str { self.as_str() }
}

pub(super) enum TagKey { Known(KnownTag), Custom(TagName) }

pub(super) struct TagFrame {
    pub(super) tag: TagKey,
    pub(super) marks: TagMarks,
    pub(super) prev_ws: WhiteSpace,
}

/// Maximum element capacity kept warm per pooled buffer after an active trim hook fires.
pub(super) const ACTIVE_TRIM_CAP: usize = 64;
/// Maximum element capacity kept warm per pooled buffer between calls in steady state.
pub(super) const MAX_RETAINED_CAP: usize = 256;

/// Per-thread `'static` scratch buffers reused across [`super::parse_html_with`] calls.
#[derive(Default)]
pub(super) struct HtmlParseScratch {
    pub(super) stack: Vec<TagFrame>,
    pub(super) list_stack: Vec<ListKind>,
    pub(super) added_arena: Vec<Mark>,
    pub(super) suppressed_arena: Vec<(u8, Mark)>,
}

const _: () = {
    const fn assert_static<T: 'static>() {}
    assert_static::<HtmlParseScratch>();
    assert!(ACTIVE_TRIM_CAP <= MAX_RETAINED_CAP);
};

#[inline]
fn clear_and_cap_vec<T>(vec: &mut Vec<T>, max_cap: usize) -> usize {
    vec.clear();
    if vec.capacity() > max_cap {
        vec.shrink_to(max_cap);
        if vec.capacity() > max_cap {
            *vec = Vec::new();
        }
    }
    vec.capacity()
}

impl HtmlParseScratch {
    fn clear(&mut self) {
        self.stack.clear();
        self.list_stack.clear();
        self.added_arena.clear();
        self.suppressed_arena.clear();
    }

    fn clear_and_cap(&mut self, max_cap: usize) -> bool {
        let kept = clear_and_cap_vec(&mut self.stack, max_cap)
            | clear_and_cap_vec(&mut self.list_stack, max_cap)
            | clear_and_cap_vec(&mut self.added_arena, max_cap)
            | clear_and_cap_vec(&mut self.suppressed_arena, max_cap);
        kept > 0
    }
}

thread_local! {
    pub(super) static HTML_PARSE_SCRATCH: RefCell<Option<HtmlParseScratch>> = const { RefCell::new(None) };
    pub(super) static HTML_PARSE_REST_EPOCH: Cell<u64> = const { Cell::new(0) };
    pub(super) static HTML_PARSE_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn take_parked() -> Option<HtmlParseScratch> {
    HTML_PARSE_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten()
}

fn park_scratch(scratch: HtmlParseScratch, expected_epoch: u64) {
    let stale = expected_epoch.wrapping_add(1);
    let mut incoming = Some(scratch);
    HTML_PARSE_SCRATCH
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut()
                && slot.is_none()
                && HTML_PARSE_REST_EPOCH.try_with(Cell::get).unwrap_or(stale) == expected_epoch
            {
                *slot = incoming.take();
            }
        })
        .ok();
    drop(incoming);
}

pub(super) fn trim_html_parse_scratch() {
    let epoch = HTML_PARSE_REST_EPOCH
        .try_with(|e| {
            let next = e.get().wrapping_add(1);
            e.set(next);
            next
        })
        .ok();
    let Some(mut scratch) = take_parked() else {
        return;
    };
    let Some(epoch) = epoch else {
        drop(scratch);
        return;
    };
    if scratch.clear_and_cap(ACTIVE_TRIM_CAP) {
        park_scratch(scratch, epoch);
    }
}

pub(super) fn release_html_parse_scratch() {
    HTML_PARSE_REST_EPOCH
        .try_with(|e| e.set(e.get().wrapping_add(1)))
        .ok();
    drop(take_parked());
}

#[cold]
#[inline(never)]
fn register_hooks() {
    register_thread_trim_hook(trim_html_parse_scratch);
    register_thread_rest_hook(release_html_parse_scratch);
}

/// RAII checkout guard carrying its per-checkout `rest_epoch` so buffers checked out before a
/// trim or rest hook fires are discarded on drop instead of repopulating TLS.
pub(super) struct HtmlParseScratchGuard {
    pub(super) scratch: HtmlParseScratch,
    rest_epoch: u64,
}

impl HtmlParseScratchGuard {
    pub(super) fn checkout() -> Self {
        if !HTML_PARSE_HOOKS_REGISTERED
            .try_with(|flag| flag.replace(true))
            .unwrap_or(true)
        {
            register_hooks();
        }
        let rest_epoch = HTML_PARSE_REST_EPOCH.try_with(Cell::get).unwrap_or(0);
        let mut scratch = take_parked().unwrap_or_default();
        scratch.clear();
        Self { scratch, rest_epoch }
    }
}

impl Drop for HtmlParseScratchGuard {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        let stale = self.rest_epoch.wrapping_add(1);
        if HTML_PARSE_REST_EPOCH.try_with(Cell::get).unwrap_or(stale) != self.rest_epoch {
            return;
        }
        let mut scratch = std::mem::take(&mut self.scratch);
        if scratch.clear_and_cap(MAX_RETAINED_CAP) {
            park_scratch(scratch, self.rest_epoch);
        }
    }
}

/// Runs `f` with a cleared [`HtmlParseScratch`] taken from this thread's slot, or a fresh
/// fallback when entered re-entrantly, under borrow contention, or during TLS teardown.
pub(super) fn with_html_parse_scratch<R>(f: impl FnOnce(&mut HtmlParseScratch) -> R) -> R {
    let mut guard = HtmlParseScratchGuard::checkout();
    debug_assert!(guard.scratch.stack.is_empty());
    debug_assert!(guard.scratch.list_stack.is_empty());
    debug_assert!(guard.scratch.added_arena.is_empty());
    debug_assert!(guard.scratch.suppressed_arena.is_empty());
    let out = f(&mut guard.scratch);
    drop(guard);
    out
}
