#![forbid(unsafe_code)]
//! Shaped-layout cache stale eviction budgets and oversized `parley::LayoutContext` scratch
//! reset state machine.

use super::{Cache, Entry};

/// Text byte length above which shaping in the shared `parley::LayoutContext` can leave
/// multi-MiB scratch vectors behind.
pub(crate) const LAYOUT_CX_RESET_TEXT_BYTES: usize = 16 << 10;

/// Consecutive quiet commits without an oversized shape before resetting `parley::LayoutContext`,
/// so consecutive streaming deltas on a >16 KiB paragraph keep Parley's shaper LRU warm.
const LAYOUT_CX_QUIET_COMMITS: u8 = 4;

/// Explicit state machine tracking whether `TextSystem::layout_cx` grew for an oversized shape
/// and has stayed quiet long enough to drop its scratch vectors.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LayoutCxScratch {
    #[default]
    Normal,
    Oversized {
        touched_this_commit: bool,
        quiet_commits: u8,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LayoutCxScratchEvent {
    OversizedShape,
    EndCommit,
    Cleared,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LayoutCxScratchEffect {
    None,
    ResetLayoutCx,
}

impl LayoutCxScratch {
    pub(crate) fn step(&mut self, event: LayoutCxScratchEvent) -> LayoutCxScratchEffect {
        match (*self, event) {
            (_, LayoutCxScratchEvent::Cleared) => {
                *self = Self::Normal;
                LayoutCxScratchEffect::None
            }
            (_, LayoutCxScratchEvent::OversizedShape) => {
                *self = Self::Oversized {
                    touched_this_commit: true,
                    quiet_commits: 0,
                };
                LayoutCxScratchEffect::None
            }
            (Self::Normal, LayoutCxScratchEvent::EndCommit) => LayoutCxScratchEffect::None,
            (
                Self::Oversized {
                    touched_this_commit: true,
                    ..
                },
                LayoutCxScratchEvent::EndCommit,
            ) => {
                *self = Self::Oversized {
                    touched_this_commit: false,
                    quiet_commits: 0,
                };
                LayoutCxScratchEffect::None
            }
            (
                Self::Oversized {
                    touched_this_commit: false,
                    quiet_commits,
                },
                LayoutCxScratchEvent::EndCommit,
            ) => {
                let next = quiet_commits.saturating_add(1);
                if next >= LAYOUT_CX_QUIET_COMMITS {
                    *self = Self::Normal;
                    LayoutCxScratchEffect::ResetLayoutCx
                } else {
                    *self = Self::Oversized {
                        touched_this_commit: false,
                        quiet_commits: next,
                    };
                    LayoutCxScratchEffect::None
                }
            }
        }
    }
}

/// Heap bytes of `layouts` (entry payloads plus hashbrown `map_bytes()`) kept after the commit
/// that used them, so recently visited tabs stay warm on back-and-forth return without hoarding
/// unbounded inactive tabs while active. Native desktop budgets 5 MiB (`6 MiB` combined across
/// all four active stale caches) so cycling across 7–8 open tabs re-links cached
/// `Rc<Layout<Ink>>` in O(1); `wasm32`, `ios`, and `android` keep a tighter 384 KiB
/// (`672 KiB` combined) ceiling for mobile/Safari memory headroom. Live entries used in the
/// current commit (or still held by mounted nodes via `touch_kept_layouts`) are never evicted
/// regardless of budget, and `TextSystem::rest` still evicts every stale entry to 0 on idle.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) const STALE_BYTES: usize = 5 << 20;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
pub(crate) const STALE_BYTES: usize = 384 << 10;

/// Stale byte budget for by-paragraph editor layouts (`TextSystem::paragraphs`).
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) const STALE_PARAGRAPH_BYTES: usize = 512 << 10;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
pub(crate) const STALE_PARAGRAPH_BYTES: usize = 96 << 10;

/// Stale byte budget for middle/tail-elided single-line labels (`TextSystem::elisions`).
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) const STALE_ELISION_BYTES: usize = 256 << 10;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
pub(crate) const STALE_ELISION_BYTES: usize = 96 << 10;

/// Stale byte budget for inline `RunLayout` entries (`TextSystem::runs`).
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) const STALE_RUN_BYTES: usize = 256 << 10;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
pub(crate) const STALE_RUN_BYTES: usize = 96 << 10;

/// Stale byte floor for `layouts` during an explicit post-close cold trim
/// (`TextSystem::trim_after_view_close` / `Tx::request_cold_trim`): immediately reclaims
/// closed views below the `5 MiB` desktop `STALE_BYTES` ceiling while keeping a compact `512 KiB`
/// warm cushion for recent labels.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) const COLD_TRIM_STALE_BYTES: usize = 512 << 10;

/// Stale byte floor for `paragraphs` during an explicit post-close cold trim.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) const COLD_TRIM_PARAGRAPH_BYTES: usize = 128 << 10;

/// Stale byte floor for `elisions` during an explicit post-close cold trim.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) const COLD_TRIM_ELISION_BYTES: usize = 64 << 10;

/// Stale byte floor for `runs` during an explicit post-close cold trim.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) const COLD_TRIM_RUN_BYTES: usize = 64 << 10;

/// Maximum commit-generation age for unreferenced stale entries retained across native desktop
/// `TextSystem::trim_unused()` sweeps.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(super) const TRIM_MAX_AGE_COMMITS: u32 = 128;

/// Shrinks an oversized sparse hashbrown table when `cache.map_bytes()` alone exceeds `budget`,
/// so a large-to-small tab transition does not pin `entry_budget = 0` across subsequent commits.
#[inline]
fn shrink_oversized_map<T>(cache: &mut Cache<T>, budget: usize) {
    if cache.map_bytes() > budget {
        let target = cache.len().saturating_add(cache.len() >> 2).max(16);
        if cache.capacity() > target {
            cache.shrink_to(target);
        }
    }
}

/// Whether a cached layout entry is still pinned live by a mounted node (`Rc::strong_count > 1`).
pub(super) trait CachePinned {
    #[inline]
    fn is_pinned(&self) -> bool {
        false
    }
}

impl<T: ?Sized> CachePinned for std::rc::Rc<T> {
    #[inline]
    fn is_pinned(&self) -> bool {
        std::rc::Rc::strong_count(self) > 1
    }
}

impl CachePinned for super::CachedElision {
    #[inline]
    fn is_pinned(&self) -> bool {
        std::rc::Rc::strong_count(&self.layout) > 1
    }
}

#[cfg(test)]
impl CachePinned for u32 {}

/// Drops what `cache` hasn't used in the current commit (`age >= 1`) once stale entries plus
/// hashbrown `map_bytes()` outgrow `budget` bytes, least recently used first, while preserving
/// entries pinned live by mounted nodes (`CachePinned::is_pinned`, i.e. `Rc::strong_count > 1`).
/// A view's layouts all share the commit it was last shown in, so the outgoing view enters the
/// `budget` LRU immediately instead of stacking unbudgeted on top of it.
fn evict_cutoff<T: CachePinned>(cache: &mut Cache<T>, g: u32, budget: usize) -> Option<(u32, usize)> {
    // Stale entry payloads + map table overhead are a subset of `heap_bytes()`; skip the bucket
    // scan when the whole cache fits inside `budget`.
    if cache.heap_bytes() <= budget {
        return None;
    }
    shrink_oversized_map(cache, budget);
    let stale = |e: &Entry<T>| g.wrapping_sub(e.used) >= 1 && !e.value.is_pinned();
    let entry_budget = budget.saturating_sub(cache.map_bytes());
    let total: usize = cache
        .values()
        .filter(|e| stale(e))
        .map(|e| e.cost as usize)
        .sum();
    if total <= entry_budget {
        return None;
    }
    let mut ages: Vec<(u32, usize)> = cache
        .values()
        .filter(|e| stale(e))
        .map(|e| (g.wrapping_sub(e.used), e.cost as usize))
        .collect();
    ages.sort_unstable_by_key(|a| a.0);
    let (mut younger, mut kept, mut cutoff) = (0usize, 0usize, u32::MAX);
    for (i, &(age, cost)) in ages.iter().enumerate() {
        if i > 0 && ages[i - 1].0 != age {
            younger = kept;
        }
        kept = kept.saturating_add(cost);
        if kept > entry_budget {
            cutoff = age;
            break;
        }
    }
    Some((cutoff, entry_budget.saturating_sub(younger)))
}

pub(super) fn evict_to<T: CachePinned>(cache: &mut Cache<T>, g: u32, budget: usize) {
    let Some((cutoff, mut room)) = evict_cutoff(cache, g, budget) else {
        return;
    };
    cache.retain(|_, e| {
        if e.value.is_pinned() {
            return true;
        }
        let (age, cost) = (g.wrapping_sub(e.used), e.cost as usize);
        age < cutoff
            || age == cutoff && cost <= room && {
                room -= cost;
                true
            }
    });
    shrink_oversized_map(cache, budget);
}

/// Like [`evict_to`], but recycles evicted single-owner `parley::Layout<Ink>` backing buffers and
/// updates `shapes` in `O(evicted)` so streaming evictions avoid full `shapes` scans.
pub(super) fn evict_to_recycling(
    cache: &mut Cache<std::rc::Rc<crate::Layout<crate::Ink>>>,
    shapes: &mut super::ShapeIndex,
    layout_ids: &mut crate::layout::id::LayoutIds,
    g: u32,
    budget: usize,
) {
    let Some((cutoff, mut room)) = evict_cutoff(cache, g, budget) else {
        return;
    };
    cache.retain_recycling(shapes, layout_ids, |_, e| {
        if e.value.is_pinned() {
            return true;
        }
        let (age, cost) = (g.wrapping_sub(e.used), e.cost as usize);
        age < cutoff
            || age == cutoff && cost <= room && {
                room -= cost;
                true
            }
    });
    shrink_oversized_map(cache, budget);
}

/// Retains entries matching `keep_always(e)` (last-commit or mounted held `Rc` entries) plus the
/// most recently used remaining entries whose commit age `g.wrapping_sub(e.used)` is `< max_age`,
/// up to `budget` total stale bytes (including `cache.map_bytes()`). Skips temporary allocations
/// when non-pinned entries already satisfy `(budget, max_age)`, keeping repeated `trim_unused()`
/// calls allocation-free.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(super) fn evict_stale_to<T>(
    cache: &mut Cache<T>,
    g: u32,
    budget: usize,
    max_age: u32,
    mut keep_always: impl FnMut(&Entry<T>) -> bool,
) {
    shrink_oversized_map(cache, budget);
    let entry_budget = budget.saturating_sub(cache.map_bytes());
    let mut has_over_age = false;
    let mut stale_bytes: usize = 0;
    for e in cache.values() {
        if keep_always(e) {
            continue;
        }
        let age = g.wrapping_sub(e.used);
        if age >= max_age {
            has_over_age = true;
        } else {
            stale_bytes = stale_bytes.saturating_add(e.cost as usize);
        }
    }
    if !has_over_age && stale_bytes <= entry_budget {
        return;
    }
    if stale_bytes <= entry_budget {
        cache.retain(|_, e| keep_always(e) || g.wrapping_sub(e.used) < max_age);
        shrink_oversized_map(cache, budget);
        return;
    }
    let mut ages: Vec<(u32, usize)> = cache
        .values()
        .filter(|&e| !keep_always(e))
        .filter_map(|e| {
            let age = g.wrapping_sub(e.used);
            (age < max_age).then_some((age, e.cost as usize))
        })
        .collect();
    ages.sort_unstable_by_key(|a| a.0);
    let (mut younger, mut kept, mut cutoff) = (0usize, 0usize, u32::MAX);
    for (i, &(age, cost)) in ages.iter().enumerate() {
        if i > 0 && ages[i - 1].0 != age {
            younger = kept;
        }
        kept = kept.saturating_add(cost);
        if kept > entry_budget {
            cutoff = age;
            break;
        }
    }
    let mut room = entry_budget.saturating_sub(younger);
    cache.retain(|_, e| {
        if keep_always(e) {
            return true;
        }
        let age = g.wrapping_sub(e.used);
        if age >= max_age {
            return false;
        }
        let cost = e.cost as usize;
        age < cutoff
            || age == cutoff && cost <= room && {
                room -= cost;
                true
            }
    });
    shrink_oversized_map(cache, budget);
}
