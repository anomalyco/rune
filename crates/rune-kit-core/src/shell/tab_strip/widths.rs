//! Intrinsic tab-width measurement caching, bound normalization, and proportional excess
//! shrinking for horizontal [`TabStrip`](super::TabStrip) layouts.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::rc::{Rc, Weak};

use rune::TextStyle;
use rune::memo::PairHasher;

use super::layout::SlotRef;
use super::{TabOverflow, TabSlot};

/// Fallback width (points) used before layout for unbuilt horizontal lazy tabs and for the
/// incoming drop gap when a horizontal strip has no visible unpinned tabs.
pub(super) const FALLBACK_CONTENT_WIDTH: f32 = 120.0;

/// Maximum strip entries kept in the runtime-scoped natural-width cache.
const KEPT: usize = 64;

/// Cache epoch: invalidates cached raw intrinsic widths when text scale, hover mode,
/// close-button presence, or resolved title font changes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct CacheEpoch {
    text_scale_bits: u32,
    hover_none: bool,
    has_close: bool,
    font_digest: (u64, u64),
}

impl CacheEpoch {
    pub(super) fn new(text_scale: f32, hover_none: bool, has_close: bool, font: TextStyle) -> Self {
        let mut h = PairHasher::new();
        font.hash(&mut h);
        Self { text_scale_bits: text_scale.to_bits(), hover_none, has_close, font_digest: h.finish128() }
    }
}

struct StripNaturals {
    epoch: CacheEpoch,
    /// Per-runtime commit generation when this strip's entry was last opened or updated.
    last_commit: u64,
    /// Unshrunk, unclamped raw `tab::intrinsic_width` per tab id.
    by_id: HashMap<String, f32>,
}

impl StripNaturals {
    fn new(epoch: CacheEpoch, last_commit: u64) -> Self {
        Self { epoch, last_commit, by_id: HashMap::default() }
    }
}

#[derive(Default)]
struct NaturalCache(HashMap<Rc<str>, Rc<RefCell<StripNaturals>>>);

fn rest_natural_cache(cache: &mut NaturalCache, commit_gen: u64) {
    cache.0.retain(|_, entry| commit_gen > 0 && entry.borrow().last_commit == commit_gen);
    for entry in cache.0.values() {
        let mut inner = entry.borrow_mut();
        if inner.by_id.capacity() > inner.by_id.len().saturating_mul(2).max(64) {
            inner.by_id.shrink_to_fit();
        }
    }
    if cache.0.is_empty() || cache.0.capacity() > cache.0.len().saturating_mul(2).max(8) {
        cache.0.shrink_to_fit();
    }
}

fn natural_cache() -> Rc<RefCell<NaturalCache>> {
    rune::runtime_slot(NaturalCache::default, Some(rest_natural_cache))
}

#[cfg(test)]
#[derive(Clone)]
pub(super) struct NaturalCacheProbe(Rc<RefCell<NaturalCache>>);

#[cfg(test)]
impl NaturalCacheProbe {
    pub(super) fn current() -> Self {
        Self(natural_cache())
    }
    pub(super) fn contains(&self, key: &str) -> bool {
        self.0.borrow().0.contains_key(key)
    }
    pub(super) fn len(&self) -> usize {
        self.0.borrow().0.len()
    }
}

/// Handle to one strip's runtime-scoped natural-width cache (for `> BAND_PAST` lazy strips).
pub(super) struct StripNaturalCache {
    cache: Rc<RefCell<NaturalCache>>,
    key: Rc<str>,
    entry: Cell<Weak<RefCell<StripNaturals>>>,
    epoch: CacheEpoch,
}

impl StripNaturalCache {
    pub(super) fn open(key: &str, epoch: CacheEpoch, slots: &[TabSlot<'_>]) -> Self {
        let cache = natural_cache();
        let commit = rune::runtime_commit_generation();
        let (stored_key, entry, existed) = {
            let mut guard = cache.borrow_mut();
            let strips = &mut guard.0;
            if let Some((stored_key, entry)) = strips.get_key_value(key) {
                (Rc::clone(stored_key), Rc::clone(entry), true)
            } else {
                if strips.len() >= KEPT {
                    strips.clear();
                }
                let stored_key: Rc<str> = Rc::from(key);
                let created = Rc::new(RefCell::new(StripNaturals::new(epoch, commit)));
                strips.insert(Rc::clone(&stored_key), Rc::clone(&created));
                (stored_key, created, false)
            }
        };
        if existed {
            let mut inner = entry.borrow_mut();
            inner.last_commit = commit;
            if inner.epoch != epoch {
                inner.epoch = epoch;
                inner.by_id.clear();
            } else if inner.by_id.len() > slots.len().saturating_mul(2).max(256) {
                let live: HashSet<&str> = slots.iter().map(|s| s.id.as_ref()).collect();
                inner.by_id.retain(|id, _| live.contains(id.as_str()));
            }
        }
        Self { cache, key: stored_key, entry: Cell::new(Rc::downgrade(&entry)), epoch }
    }

    fn upgrade_entry(&self) -> Option<Rc<RefCell<StripNaturals>>> {
        let weak = self.entry.take();
        let hit = weak.upgrade();
        self.entry.set(weak);
        hit
    }

    /// Cached raw unshrunk intrinsic width for tab `id`, if previously measured in this epoch.
    pub(super) fn get(&self, id: &str) -> Option<f32> {
        let entry = self.upgrade_entry().or_else(|| {
            let guard = self.cache.borrow();
            let existing = Rc::clone(guard.0.get(&self.key)?);
            self.entry.set(Rc::downgrade(&existing));
            Some(existing)
        })?;
        let inner = entry.borrow();
        if inner.epoch != self.epoch {
            return None;
        }
        inner.by_id.get(id).copied().filter(|w| w.is_finite() && *w > 0.0)
    }

    /// Records the raw unshrunk intrinsic width for tab `id` (clamped to `>= 0.0`).
    pub(super) fn record(&self, id: &str, raw: f32) {
        if !raw.is_finite() {
            return;
        }
        let clamped = raw.max(0.0);
        let commit = rune::runtime_commit_generation();
        let entry = self.upgrade_entry().unwrap_or_else(|| {
            let mut guard = self.cache.borrow_mut();
            let entry = if let Some(existing) = guard.0.get(&self.key) {
                Rc::clone(existing)
            } else {
                let created = Rc::new(RefCell::new(StripNaturals::new(self.epoch, commit)));
                guard.0.insert(Rc::clone(&self.key), Rc::clone(&created));
                created
            };
            self.entry.set(Rc::downgrade(&entry));
            entry
        });
        let mut inner = entry.borrow_mut();
        inner.last_commit = commit;
        if inner.epoch != self.epoch {
            inner.epoch = self.epoch;
            inner.by_id.clear();
        }
        if let Some(slot) = inner.by_id.get_mut(id) {
            *slot = clamped;
        } else {
            inner.by_id.insert(id.to_owned(), clamped);
        }
    }
}

fn default_horizontal_bounds() -> (f32, f32, f32) {
    match TabOverflow::HORIZONTAL_DEFAULT {
        TabOverflow::ShrinkThenScroll { min_width, max_width, pinned_width, .. } => (min_width, max_width, pinned_width),
        TabOverflow::Scroll { .. } => (28.0, 224.0, 36.0),
    }
}

/// Resolves `(min_width, max_width, pinned_width)` for horizontal `TabOverflow::Scroll` strips,
/// defaulting to [`TabOverflow::HORIZONTAL_DEFAULT`]'s bounds and guarding against negative or
/// non-finite values (`max_width` may be `f32::INFINITY` for uncapped content width; `NaN` bounds
/// behave like [`TabOverflow::tab_width`]).
pub(super) fn scroll_bounds(min_opt: Option<f32>, max_opt: Option<f32>, pinned_opt: Option<f32>) -> (f32, f32, f32) {
    let (def_min, def_max, def_pinned) = default_horizontal_bounds();
    let min_w = match min_opt {
        Some(v) if v.is_nan() => v,
        Some(v) if v.is_finite() => v.max(0.0),
        _ => def_min,
    };
    let max_w = match max_opt {
        Some(v) if v.is_nan() => v,
        Some(v) => v.max(0.0),
        None => def_max,
    };
    let pinned_w = match pinned_opt {
        Some(v) if v.is_finite() => v.max(0.0),
        _ => def_pinned,
    };
    (min_w, max_w, pinned_w)
}

/// Normalizes `(min_width, max_width, pinned_width)` for `ShrinkThenScroll` with
/// `intrinsic_widths(true)` so `min_w` and `pinned_w` are always finite and `>= 0.0`, and
/// `max_w >= min_w` (finite or `+∞` for uncapped intrinsic widths).
///
/// - `NaN` or `-∞` `min_width` opens the lower bound (`0.0`); `+∞` `min_width` falls back to
///   [`TabOverflow::HORIZONTAL_DEFAULT`]'s minimum so measurement never yields `+∞`.
/// - `NaN`, `-∞`, or `< min_w` `max_width` collapses to `min_w` (minimum wins).
/// - Non-finite `pinned_width` falls back to [`TabOverflow::HORIZONTAL_DEFAULT`]'s pinned width.
pub(super) fn shrink_intrinsic_bounds(min_width: f32, max_width: f32, pinned_width: f32) -> (f32, f32, f32) {
    let (def_min, _, def_pinned) = default_horizontal_bounds();
    let min_w = if min_width.is_finite() {
        min_width.max(0.0)
    } else if min_width.is_nan() || min_width.is_sign_negative() {
        0.0
    } else {
        def_min
    };
    let max_w = if max_width.is_nan() || max_width < min_w {
        min_w
    } else {
        max_width
    };
    let pinned_w = if pinned_width.is_finite() { pinned_width.max(0.0) } else { def_pinned };
    (min_w, max_w, pinned_w)
}

/// Clamps a raw intrinsic tab width against `(min_w, max_w)` without panicking on inverted or
/// `NaN` bounds (`min_w` wins when `min_w > max_w` or `max_w` is `NaN`).
pub(super) fn clamp_tab_width(raw: f32, min_w: f32, max_w: f32) -> f32 {
    rune_headless::tab_strip::clamp_tab_width(raw, min_w, max_w)
}

/// Mean width of visible unpinned tabs clamped to `(min_w, max_w)`, falling back to
/// `FALLBACK_CONTENT_WIDTH` when none are visible.
pub(super) fn mean_unpinned_width(ws: &[f32], slots: SlotRef<'_, '_>, hidden: &[bool], min_w: f32, max_w: f32) -> f32 {
    let (sum, n) = ws.iter().enumerate().fold((0.0f32, 0usize), |(s, n), (i, &w)| {
        if !slots.pinned(i) && !hidden[i] && w.is_finite() { (s + w, n + 1) } else { (s, n) }
    });
    clamp_tab_width(if n > 0 { sum / n as f32 } else { FALLBACK_CONTENT_WIDTH }, min_w, max_w)
}

/// Proportional shrink ratio in `0.0..=1.0` for unpinned tabs sharing `budget` points above
/// `min_w`, so all unpinned tabs reach `min_w` together before scrolling.
pub(super) fn intrinsic_shrink_ratio(naturals: impl Iterator<Item = f32>, budget: f32, min_w: f32) -> f32 {
    let floor = if min_w.is_finite() { min_w.max(0.0) } else { 0.0 };
    let (mut total_floor, mut total_excess) = (0.0f32, 0.0f32);
    for nat in naturals {
        if !nat.is_finite() {
            continue;
        }
        let nat = nat.max(0.0);
        total_floor += nat.min(floor);
        total_excess += (nat - floor).max(0.0);
    }
    if total_excess <= 0.0 || !budget.is_finite() {
        return if budget.is_nan() || budget.is_sign_positive() { 1.0 } else { 0.0 };
    }
    ((budget - total_floor) / total_excess).clamp(0.0, 1.0)
}

/// Applies `ratio` to natural width `nat` above `min_w`: `floor + (nat - floor) * ratio`.
pub(super) fn apply_shrink_ratio(nat: f32, min_w: f32, ratio: f32) -> f32 {
    let floor = if min_w.is_finite() { min_w.max(0.0) } else { 0.0 };
    if !nat.is_finite() {
        return floor;
    }
    let nat = nat.max(0.0);
    let r = if ratio.is_finite() { ratio.clamp(0.0, 1.0) } else { 1.0 };
    if nat <= floor { nat } else { floor + (nat - floor) * r }
}

#[cfg(test)]
#[path = "widths_tests.rs"]
mod tests;
