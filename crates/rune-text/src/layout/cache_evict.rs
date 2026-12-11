#![forbid(unsafe_code)]
//! Shaped-layout cache stale eviction budgets and oversized `parley::LayoutContext` scratch
//! reset state machine.

use super::Cache;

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
                *self = Self::Oversized { touched_this_commit: true, quiet_commits: 0 };
                LayoutCxScratchEffect::None
            }
            (Self::Normal, LayoutCxScratchEvent::EndCommit) => LayoutCxScratchEffect::None,
            (Self::Oversized { touched_this_commit: true, .. }, LayoutCxScratchEvent::EndCommit) => {
                *self = Self::Oversized { touched_this_commit: false, quiet_commits: 0 };
                LayoutCxScratchEffect::None
            }
            (Self::Oversized { touched_this_commit: false, quiet_commits }, LayoutCxScratchEvent::EndCommit) => {
                let next = quiet_commits.saturating_add(1);
                if next >= LAYOUT_CX_QUIET_COMMITS {
                    *self = Self::Normal;
                    LayoutCxScratchEffect::ResetLayoutCx
                } else {
                    *self = Self::Oversized { touched_this_commit: false, quiet_commits: next };
                    LayoutCxScratchEffect::None
                }
            }
        }
    }
}

/// Heap bytes of `layouts` kept after the commits that used them, so a dense inactive tab
/// stays warm on back-and-forth return without hoarding many inactive tabs while active.
/// 384 KiB (`672 KiB` combined across all four active stale caches) caps multi-tab spikes
/// between active trims; live entries used in the current and previous commits (or still held
/// by mounted nodes via `touch_kept_layouts`) are never evicted regardless of budget, and
/// `TextSystem::rest` still evicts every stale entry to 0 on idle.
pub(crate) const STALE_BYTES: usize = 384 << 10;
/// Stale byte budget for by-paragraph editor layouts (`TextSystem::paragraphs`).
pub(crate) const STALE_PARAGRAPH_BYTES: usize = 96 << 10;
/// Stale byte budget for middle/tail-elided single-line labels (`TextSystem::elisions`).
pub(crate) const STALE_ELISION_BYTES: usize = 96 << 10;
/// Stale byte budget for inline `RunLayout` entries (`TextSystem::runs`).
pub(crate) const STALE_RUN_BYTES: usize = 96 << 10;

/// Drops what `cache` hasn't used in the last two commits once it outgrows `budget` bytes,
/// least recently used first. A view's layouts all share the commit it was last shown in, so
/// that commit's are kept while the budget lasts rather than all dropped together.
pub(super) fn evict_to<T>(cache: &mut Cache<T>, g: u32, budget: usize) {
    // Stale bytes are a subset of all cached bytes; skip the bucket scan when the whole cache fits.
    if cache.total_bytes() <= budget as u64 {
        return;
    }
    let stale = |used: u32| g.wrapping_sub(used) >= 2;
    let total: usize = cache.values().filter(|e| stale(e.used)).map(|e| e.cost as usize).sum();
    if total <= budget {
        return;
    }
    let mut ages: Vec<(u32, usize)> = cache
        .values()
        .filter(|e| stale(e.used))
        .map(|e| (g.wrapping_sub(e.used), e.cost as usize))
        .collect();
    ages.sort_unstable_by_key(|a| a.0);
    let (mut younger, mut kept, mut cutoff) = (0, 0, u32::MAX);
    for (i, &(age, cost)) in ages.iter().enumerate() {
        if i > 0 && ages[i - 1].0 != age {
            younger = kept;
        }
        kept += cost;
        if kept > budget {
            cutoff = age;
            break;
        }
    }
    let mut room = budget - younger;
    cache.retain(|_, e| {
        let (age, cost) = (g.wrapping_sub(e.used), e.cost as usize);
        age < cutoff || age == cutoff && cost <= room && { room -= cost; true }
    });
}
