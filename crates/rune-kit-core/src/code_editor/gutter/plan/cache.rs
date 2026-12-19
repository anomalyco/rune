//! Fold-aware bounded cache and shared empty `Rc` slices for [`super::GutterPlan`].

use std::cell::RefCell;
use std::collections::VecDeque;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use super::AlignedGutterLine;
use super::super::wrap_rows::CachedLineMetrics;
use crate::code_editor::fold::{FoldMap, FoldMarker};

const MAX_PLAN_CACHE_ENTRIES: usize = 4;
pub(super) const MAX_PLAN_CACHE_BYTES: usize = 256 * 1024;

#[cfg(test)]
pub(in crate::code_editor::gutter) const TEST_MAX_PLAN_CACHE_BYTES: usize = MAX_PLAN_CACHE_BYTES;

pub(super) fn empty_rows() -> Rc<[usize]> {
    rune_core::tls::thread_local! { static E: Rc<[usize]> = Rc::from([]); }
    E.with(Rc::clone)
}

pub(super) fn empty_row_ys() -> Rc<[f32]> {
    rune_core::tls::thread_local! { static E: Rc<[f32]> = Rc::from([]); }
    E.with(Rc::clone)
}

pub(super) fn empty_aligned_lines() -> Rc<[AlignedGutterLine]> {
    rune_core::tls::thread_local! { static E: Rc<[AlignedGutterLine]> = Rc::from([]); }
    E.with(Rc::clone)
}

pub(super) fn empty_num_ranges() -> Rc<[(u32, u32)]> {
    rune_core::tls::thread_local! { static E: Rc<[(u32, u32)]> = Rc::from([]); }
    E.with(Rc::clone)
}

pub(super) fn empty_line_bounds() -> Rc<[(f32, f32, f32)]> {
    rune_core::tls::thread_local! { static E: Rc<[(f32, f32, f32)]> = Rc::from([]); }
    E.with(Rc::clone)
}

pub(super) fn empty_fold_markers() -> Rc<[FoldMarker]> {
    rune_core::tls::thread_local! { static E: Rc<[FoldMarker]> = Rc::from([]); }
    E.with(Rc::clone)
}

pub(super) fn empty_collapsed_fold_ends() -> Rc<[(usize, usize)]> {
    rune_core::tls::thread_local! { static E: Rc<[(usize, usize)]> = Rc::from([]); }
    E.with(Rc::clone)
}

/// Computes a stable fold signature over `folds.ranges()` `(start_line, end_line, collapsed)`.
/// Returns `0` when no folds are present and sets bit `0` (`!= 0`) whenever folds exist.
pub(super) fn folds_signature(folds: Option<&FoldMap>) -> u64 {
    let Some(folds) = folds.filter(|f| f.has_folds()) else {
        return 0;
    };
    let mut h = DefaultHasher::new();
    let ranges = folds.ranges();
    ranges.len().hash(&mut h);
    for r in ranges {
        (r.start_line, r.end_line, r.collapsed).hash(&mut h);
    }
    h.finish() | 1
}

#[derive(Clone)]
pub(super) struct CachedGutterPlan {
    pub(super) first_line: usize,
    pub(super) vis_count: usize,
    pub(super) line_px_bits: u32,
    pub(super) folds_sig: u64,
    pub(super) line_metrics: CachedLineMetrics,
    pub(super) gutter_text: Rc<str>,
    pub(super) fold_markers: Rc<[FoldMarker]>,
    pub(super) collapsed_fold_ends: Rc<[(usize, usize)]>,
    pub(super) vis_sources: Rc<[usize]>,
    pub(super) row_to_source_line: Rc<[usize]>,
    pub(super) row_ys: Rc<[f32]>,
    pub(super) uniform_rows: Option<(usize, f32)>,
    pub(super) total_height: f32,
    pub(super) aligned_lines: Rc<[AlignedGutterLine]>,
    pub(super) num_ranges: Rc<[(u32, u32)]>,
    pub(super) line_bounds: Rc<[(f32, f32, f32)]>,
    pub(super) bytes: usize,
}

impl CachedGutterPlan {
    #[inline]
    pub(super) fn has_folds(&self) -> bool {
        self.folds_sig != 0
    }

    #[inline]
    fn matches(
        &self,
        first_line: usize,
        vis_count: usize,
        line_px: f32,
        folds_sig: u64,
        line_metrics: &CachedLineMetrics,
    ) -> bool {
        self.first_line == first_line
            && self.vis_count == vis_count
            && self.line_px_bits == line_px.to_bits()
            && self.folds_sig == folds_sig
            && self.line_metrics.same_layout(line_metrics)
    }
}

#[derive(Default)]
pub(in crate::code_editor::gutter) struct GutterPlanCache {
    entries: VecDeque<CachedGutterPlan>,
    bytes: usize,
}

impl GutterPlanCache {
    #[cfg(test)]
    pub(in crate::code_editor::gutter) fn bytes(&self) -> usize {
        self.bytes
    }

    fn clear(&mut self, _commit_gen: u64) {
        self.entries.clear();
        self.entries.shrink_to_fit();
        self.bytes = 0;
    }

    pub(super) fn get(
        &mut self,
        first_line: usize,
        vis_count: usize,
        line_px: f32,
        folds_sig: u64,
        line_metrics: &CachedLineMetrics,
    ) -> Option<CachedGutterPlan> {
        let pos = self
            .entries
            .iter()
            .position(|e| e.matches(first_line, vis_count, line_px, folds_sig, line_metrics))?;
        let last = self.entries.len() - 1;
        if pos != last
            && let Some(entry) = self.entries.remove(pos)
        {
            self.entries.push_back(entry);
        }
        self.entries.back().cloned()
    }

    pub(super) fn insert(&mut self, entry: CachedGutterPlan) {
        if entry.bytes > MAX_PLAN_CACHE_BYTES {
            return;
        }
        let line_px = f32::from_bits(entry.line_px_bits);
        if let Some(pos) = self.entries.iter().position(|e| {
            e.matches(entry.first_line, entry.vis_count, line_px, entry.folds_sig, &entry.line_metrics)
        }) && let Some(old) = self.entries.remove(pos)
        {
            self.bytes = self.bytes.saturating_sub(old.bytes);
        }
        self.bytes = self.bytes.saturating_add(entry.bytes);
        self.entries.push_back(entry);
        while (self.entries.len() > MAX_PLAN_CACHE_ENTRIES
            || (self.bytes > MAX_PLAN_CACHE_BYTES && self.entries.len() > 1))
            && let Some(dropped) = self.entries.pop_front()
        {
            self.bytes = self.bytes.saturating_sub(dropped.bytes);
        }
    }
}

pub(in crate::code_editor::gutter) fn plan_cache_slot() -> Rc<RefCell<GutterPlanCache>> {
    rune::runtime_slot_with_trim(
        GutterPlanCache::default,
        Some(GutterPlanCache::clear),
        Some(GutterPlanCache::clear),
    )
}
