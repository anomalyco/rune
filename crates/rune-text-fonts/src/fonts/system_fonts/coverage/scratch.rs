//! Per-thread scratch pool and deduplication helpers for `FontState::load_fallbacks` off browser
//! `wasm32`.
//!
//! Buffers are strictly `'static`, cleared on checkout and before parking (dropping every
//! `FamilyCoverage` handle between calls), trimmed under [`ACTIVE_TRIM_CAP`] on active thread
//! trim hooks (using [`hash_usable_cap`] for `FxHashMap`/`FxHashSet`), and released to `0 B`
//! on thread rest hooks.

use std::cell::{Cell, RefCell};
use std::ops::Range;

use rune_core::rest_hooks::{hash_usable_cap, register_thread_rest_hook, register_thread_trim_hook};
use rune_core::{FxHashMap, FxHashSet};

use crate::fonts::collection::FontCollection;
use crate::fonts::fallback;
use crate::fonts::locale::Attributes;

use super::FamilyCoverage;

/// Maximum element capacity kept warm per pooled buffer after an active thread trim hook fires.
pub(super) const ACTIVE_TRIM_CAP: usize = 64;
/// Maximum element capacity kept warm per pooled buffer between calls in steady state.
pub(super) const MAX_RETAINED_CAP: usize = 512;

/// Reusable per-thread buffers and `char` deduplication sets for `load_fallbacks`.
///
/// `FxHashMap`/`FxHashSet` are used solely on internal `[u8; 4]` script tags and `char` keys.
#[derive(Default)]
pub(super) struct LoadFallbacksScratch {
    pub(super) span_covs: Vec<(usize, Range<usize>, FamilyCoverage)>,
    pub(super) span_explicit_covs: Vec<(usize, FamilyCoverage)>,
    pub(super) script_covs: FxHashMap<[u8; 4], FamilyCoverage>,
    pub(super) scripts: Vec<(usize, char)>,
    pub(super) cjk: Vec<char>,
    pub(super) cjk_more: Vec<char>,
    pub(super) missing: Vec<char>,
    pub(super) emoji_chars: Vec<char>,
    pub(super) math_chars: Vec<char>,
    pub(super) symbol_math_chars: Vec<char>,
    pub(super) seen_missing: FxHashSet<char>,
    pub(super) seen_cjk: FxHashSet<char>,
    pub(super) seen_cjk_more: FxHashSet<char>,
    pub(super) seen_emoji: FxHashSet<char>,
    pub(super) seen_math: FxHashSet<char>,
    pub(super) seen_symbol_math: FxHashSet<char>,
}

impl LoadFallbacksScratch {
    fn clear(&mut self) {
        self.span_covs.clear();
        self.span_explicit_covs.clear();
        self.script_covs.clear();
        self.scripts.clear();
        self.cjk.clear();
        self.cjk_more.clear();
        self.missing.clear();
        self.emoji_chars.clear();
        self.math_chars.clear();
        self.symbol_math_chars.clear();
        self.seen_missing.clear();
        self.seen_cjk.clear();
        self.seen_cjk_more.clear();
        self.seen_emoji.clear();
        self.seen_math.clear();
        self.seen_symbol_math.clear();
    }
}

/// Appends `ch` to `vec` if absent from `seen`, preserving insertion order.
#[inline]
pub(super) fn push_unique_char(vec: &mut Vec<char>, seen: &mut FxHashSet<char>, ch: char) -> bool {
    if !seen.insert(ch) { return false; }
    vec.push(ch);
    true
}

/// Moves any characters in `pending` not covered by `families` into `missing` (and into
/// `symbol_math` when `symbol_math` is `Some` and `needs_symbols` holds off Windows).
#[allow(clippy::too_many_arguments)]
pub(super) fn drain_uncovered(
    fonts: &FontCollection,
    family_aliases: &crate::fonts::aliases::FamilyAliases,
    fallbacks: &super::super::Fallbacks,
    math_unloaded: bool,
    pending: &mut Vec<char>,
    families: &[&str],
    attributes: Attributes,
    missing: &mut Vec<char>,
    seen_missing: &mut FxHashSet<char>,
    mut symbol_math: Option<(&mut Vec<char>, &mut FxHashSet<char>)>,
) {
    if pending.is_empty() { return; }
    let mut cov = if families.is_empty() {
        None
    } else {
        Some(FamilyCoverage::from_names(fonts, family_aliases, families.iter().copied(), attributes))
    };
    for ch in pending.drain(..) {
        if cov.as_mut().is_some_and(|c| c.covers(fonts, ch)) { continue; }
        if !fallbacks.asked.contains(&ch) { push_unique_char(missing, seen_missing, ch); }
        if let Some((sm, seen_sm)) = symbol_math.as_mut()
            && !cfg!(windows)
            && math_unloaded
            && fallback::needs_symbols(ch)
        {
            push_unique_char(sm, seen_sm, ch);
        }
    }
}

rune_core::tls::thread_local! {
    pub(super) static LOAD_FALLBACKS_SCRATCH: RefCell<Option<LoadFallbacksScratch>> = const { RefCell::new(None) };
    pub(super) static LOAD_FALLBACKS_REST_EPOCH: Cell<u64> = const { Cell::new(0) };
    static LOAD_FALLBACKS_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

#[inline]
fn clear_and_cap_vec<T>(vec: &mut Vec<T>, max_cap: usize) -> bool {
    vec.clear();
    if vec.capacity() > max_cap {
        vec.shrink_to(max_cap);
        if vec.capacity() > max_cap { *vec = Vec::new(); }
    }
    vec.capacity() > 0
}

#[inline]
fn clear_and_cap_set(set: &mut FxHashSet<char>, max_cap: usize) -> bool {
    set.clear();
    let bound = hash_usable_cap(max_cap);
    if set.capacity() > bound {
        set.shrink_to(max_cap);
        if set.capacity() > bound { *set = FxHashSet::default(); }
    }
    set.capacity() > 0
}

#[inline]
fn clear_and_cap_map<V>(map: &mut FxHashMap<[u8; 4], V>, max_cap: usize) -> bool {
    map.clear();
    let bound = hash_usable_cap(max_cap);
    if map.capacity() > bound {
        map.shrink_to(max_cap);
        if map.capacity() > bound { *map = FxHashMap::default(); }
    }
    map.capacity() > 0
}

fn clear_and_cap_scratch(scratch: &mut LoadFallbacksScratch, max_cap: usize) -> bool {
    let mut keep = clear_and_cap_vec(&mut scratch.span_covs, max_cap);
    keep |= clear_and_cap_vec(&mut scratch.span_explicit_covs, max_cap);
    keep |= clear_and_cap_map(&mut scratch.script_covs, max_cap);
    keep |= clear_and_cap_vec(&mut scratch.scripts, max_cap);
    keep |= clear_and_cap_vec(&mut scratch.cjk, max_cap);
    keep |= clear_and_cap_vec(&mut scratch.cjk_more, max_cap);
    keep |= clear_and_cap_vec(&mut scratch.missing, max_cap);
    keep |= clear_and_cap_vec(&mut scratch.emoji_chars, max_cap);
    keep |= clear_and_cap_vec(&mut scratch.math_chars, max_cap);
    keep |= clear_and_cap_vec(&mut scratch.symbol_math_chars, max_cap);
    keep |= clear_and_cap_set(&mut scratch.seen_missing, max_cap);
    keep |= clear_and_cap_set(&mut scratch.seen_cjk, max_cap);
    keep |= clear_and_cap_set(&mut scratch.seen_cjk_more, max_cap);
    keep |= clear_and_cap_set(&mut scratch.seen_emoji, max_cap);
    keep |= clear_and_cap_set(&mut scratch.seen_math, max_cap);
    keep | clear_and_cap_set(&mut scratch.seen_symbol_math, max_cap)
}

#[inline]
fn take_pooled_scratch() -> Option<LoadFallbacksScratch> {
    LOAD_FALLBACKS_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten()
}

pub(super) fn park_scratch(scratch: LoadFallbacksScratch, expected_epoch: u64) {
    let stale = expected_epoch.wrapping_add(1);
    let mut incoming = Some(scratch);
    LOAD_FALLBACKS_SCRATCH
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut()
                && slot.is_none()
                && LOAD_FALLBACKS_REST_EPOCH.try_with(Cell::get).unwrap_or(stale) == expected_epoch
            {
                *slot = incoming.take();
            }
        })
        .ok();
    drop(incoming);
}

fn trim_load_fallbacks_scratch() {
    let epoch = LOAD_FALLBACKS_REST_EPOCH
        .try_with(|e| { let next = e.get().wrapping_add(1); e.set(next); next })
        .ok();
    let Some(mut scratch) = take_pooled_scratch() else { return };
    let Some(epoch) = epoch else { drop(scratch); return };
    if clear_and_cap_scratch(&mut scratch, ACTIVE_TRIM_CAP) { park_scratch(scratch, epoch); }
}

fn release_load_fallbacks_scratch() {
    LOAD_FALLBACKS_REST_EPOCH.try_with(|e| e.set(e.get().wrapping_add(1))).ok();
    let evicted = take_pooled_scratch();
    drop(evicted);
}

#[cold]
#[inline(never)]
fn register_load_fallbacks_hooks() {
    register_thread_trim_hook(trim_load_fallbacks_scratch);
    register_thread_rest_hook(release_load_fallbacks_scratch);
}

struct LoadFallbacksScratchGuard {
    scratch: LoadFallbacksScratch,
    rest_epoch: u64,
}

impl Drop for LoadFallbacksScratchGuard {
    fn drop(&mut self) {
        let stale = self.rest_epoch.wrapping_add(1);
        if LOAD_FALLBACKS_REST_EPOCH.try_with(Cell::get).unwrap_or(stale) != self.rest_epoch {
            return;
        }
        let mut scratch = std::mem::take(&mut self.scratch);
        if clear_and_cap_scratch(&mut scratch, MAX_RETAINED_CAP) {
            park_scratch(scratch, self.rest_epoch);
        }
    }
}

/// Runs `f` with a cleared [`LoadFallbacksScratch`] taken from this thread's slot, or a fresh
/// fallback when entered re-entrantly, under borrow contention, or during TLS teardown.
pub(super) fn with_load_fallbacks_scratch<R>(f: impl FnOnce(&mut LoadFallbacksScratch) -> R) -> R {
    if !LOAD_FALLBACKS_HOOKS_REGISTERED.try_with(|flag| flag.replace(true)).unwrap_or(true) {
        register_load_fallbacks_hooks();
    }
    let rest_epoch = LOAD_FALLBACKS_REST_EPOCH.try_with(Cell::get).unwrap_or(0);
    let mut scratch = take_pooled_scratch().unwrap_or_default();
    scratch.clear();
    let mut guard = LoadFallbacksScratchGuard { scratch, rest_epoch };
    let out = f(&mut guard.scratch);
    drop(guard);
    out
}
