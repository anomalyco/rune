//! Scratch pools, waiting-run probes, and eager/classified splice thresholds for
//! [`TextSystem::try_splice_paragraphs`].

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::hash::Hash;
use std::ops::{Deref, DerefMut};
use rune_core::fx::FxHashMap;
use rune_core::rest_hooks::{register_thread_rest_hook, register_thread_trim_hook};
use super::super::*;

const MAX_DIRTY_SCRATCH_CAP: usize = 256;
const TRIM_SHARED_MAP_CAP: usize = 256;
const MAX_SHARED_MAP_CAP: usize = 512;
type NewSharedMap = FxHashMap<usize, (usize, usize, usize)>;
type OldSharedMap = FxHashMap<usize, usize>;

#[inline]
fn clear_and_cap_vec<T>(v: &mut Vec<T>, cap: usize) -> bool {
    v.clear();
    if v.capacity() > cap { v.shrink_to(cap); if v.capacity() > cap { *v = Vec::new(); } }
    v.capacity() > 0
}

#[inline]
fn clear_and_cap_map<K: Eq + Hash, V>(m: &mut FxHashMap<K, V>, cap: usize) -> bool {
    m.clear();
    let b = crate::hash_usable_cap(cap);
    if m.capacity() > b { m.shrink_to(cap); if m.capacity() > b { *m = FxHashMap::default(); } }
    m.capacity() > 0
}

#[derive(Default)]
struct SpliceClassifyScratch {
    dirty_found: Vec<Found>,
    dirty_paragraphs: Vec<Paragraph>,
    new_shared: NewSharedMap,
    old_shared: OldSharedMap,
}
impl SpliceClassifyScratch {
    fn has_capacity(&self) -> bool {
        self.dirty_found.capacity() > 0 || self.dirty_paragraphs.capacity() > 0
            || self.new_shared.capacity() > 0 || self.old_shared.capacity() > 0
    }
    fn clear_and_cap(&mut self, map_cap: usize) -> bool {
        clear_and_cap_vec(&mut self.dirty_found, MAX_DIRTY_SCRATCH_CAP)
            | clear_and_cap_vec(&mut self.dirty_paragraphs, MAX_DIRTY_SCRATCH_CAP)
            | clear_and_cap_map(&mut self.new_shared, map_cap)
            | clear_and_cap_map(&mut self.old_shared, map_cap)
    }
}

rune_core::tls::thread_local! {
    static SPLICE_CLASSIFY_SCRATCH: RefCell<Option<SpliceClassifyScratch>> = const { RefCell::new(None) };
    static SPLICE_REST_EPOCH: Cell<u64> = const { Cell::new(0) };
    static SPLICE_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn take_splice_slot() -> Option<SpliceClassifyScratch> {
    SPLICE_CLASSIFY_SCRATCH.try_with(|c| c.try_borrow_mut().ok().and_then(|mut s| s.take())).ok().flatten()
}
fn park_splice_slot(scratch: SpliceClassifyScratch, expected_epoch: u64) {
    let stale = expected_epoch.wrapping_add(1);
    let mut incoming = Some(scratch);
    let evicted = SPLICE_CLASSIFY_SCRATCH.try_with(|c| {
        let mut slot = c.try_borrow_mut().ok()?;
        if slot.is_some() || SPLICE_REST_EPOCH.try_with(Cell::get).unwrap_or(stale) != expected_epoch { return None; }
        slot.replace(incoming.take()?)
    }).ok().flatten();
    drop(evicted);
    drop(incoming);
}
fn trim_splice_classify_scratch() {
    let epoch = SPLICE_REST_EPOCH.try_with(|e| { let n = e.get().wrapping_add(1); e.set(n); n }).ok();
    let taken = take_splice_slot();
    if let (Some(mut s), Some(epoch)) = (taken, epoch) && s.clear_and_cap(TRIM_SHARED_MAP_CAP) { park_splice_slot(s, epoch); }
}
fn release_splice_classify_scratch() {
    SPLICE_REST_EPOCH.try_with(|e| e.set(e.get().wrapping_add(1))).ok();
    drop(take_splice_slot());
}
#[cold]
#[inline(never)]
fn register_splice_hooks() {
    register_thread_trim_hook(trim_splice_classify_scratch);
    register_thread_rest_hook(release_splice_classify_scratch);
}
#[inline]
fn ensure_splice_hooks_registered() {
    if !SPLICE_HOOKS_REGISTERED.try_with(|f| f.replace(true)).unwrap_or(true) { register_splice_hooks(); }
}
fn take_splice_field<T: Default>(pick: impl FnOnce(&mut SpliceClassifyScratch) -> &mut T) -> T {
    let mut empty: Option<SpliceClassifyScratch> = None;
    let taken = SPLICE_CLASSIFY_SCRATCH.try_with(|c| {
        let mut slot = c.try_borrow_mut().ok()?;
        let s = slot.as_mut()?;
        let val = std::mem::take(pick(s));
        if !s.has_capacity() { empty = slot.take(); }
        Some(val)
    }).ok().flatten();
    drop(empty);
    taken.unwrap_or_default()
}
fn park_splice_field<T>(val: T, expected_epoch: u64, is_empty: impl FnOnce(&T) -> bool, pick: impl FnOnce(&mut SpliceClassifyScratch) -> &mut T) {
    let stale = expected_epoch.wrapping_add(1);
    let mut incoming = Some(val);
    let evicted = SPLICE_CLASSIFY_SCRATCH.try_with(|c| {
        let mut slot = c.try_borrow_mut().ok()?;
        if SPLICE_REST_EPOCH.try_with(Cell::get).unwrap_or(stale) != expected_epoch { return None; }
        let target = pick(slot.get_or_insert_with(SpliceClassifyScratch::default));
        if !is_empty(target) { return None; }
        Some(std::mem::replace(target, incoming.take()?))
    }).ok().flatten();
    drop(evicted);
    drop(incoming);
}

struct SharedMapsGuard { new_shared: NewSharedMap, old_shared: OldSharedMap, rest_epoch: u64 }
impl Drop for SharedMapsGuard {
    fn drop(&mut self) {
        if std::thread::panicking() { return; }
        let stale = self.rest_epoch.wrapping_add(1);
        if SPLICE_REST_EPOCH.try_with(Cell::get).unwrap_or(stale) != self.rest_epoch { return; }
        let (mut ns, mut os) = (std::mem::take(&mut self.new_shared), std::mem::take(&mut self.old_shared));
        if clear_and_cap_map(&mut ns, MAX_SHARED_MAP_CAP) { park_splice_field(ns, self.rest_epoch, |m| m.capacity() == 0, |s| &mut s.new_shared); }
        if clear_and_cap_map(&mut os, MAX_SHARED_MAP_CAP) { park_splice_field(os, self.rest_epoch, |m| m.capacity() == 0, |s| &mut s.old_shared); }
    }
}
fn with_shared_maps<R>(f: impl FnOnce(&mut NewSharedMap, &mut OldSharedMap) -> R) -> R {
    ensure_splice_hooks_registered();
    let rest_epoch = SPLICE_REST_EPOCH.try_with(Cell::get).unwrap_or(0);
    let (mut ns, mut os) = (take_splice_field(|s| &mut s.new_shared), take_splice_field(|s| &mut s.old_shared));
    ns.clear(); os.clear();
    let mut guard = SharedMapsGuard { new_shared: ns, old_shared: os, rest_epoch };
    let out = f(&mut guard.new_shared, &mut guard.old_shared);
    drop(guard);
    out
}

pub(super) struct DirtyVecGuard<T> {
    vec: Vec<T>,
    epoch: u64,
    pick: fn(&mut SpliceClassifyScratch) -> &mut Vec<T>,
}
impl<T> Deref for DirtyVecGuard<T> {
    type Target = Vec<T>;
    #[inline] fn deref(&self) -> &Vec<T> { &self.vec }
}
impl<T> DerefMut for DirtyVecGuard<T> {
    #[inline] fn deref_mut(&mut self) -> &mut Vec<T> { &mut self.vec }
}
impl<T> Drop for DirtyVecGuard<T> {
    fn drop(&mut self) {
        if std::thread::panicking() { return; }
        let stale = self.epoch.wrapping_add(1);
        if SPLICE_REST_EPOCH.try_with(Cell::get).unwrap_or(stale) != self.epoch { return; }
        let mut vec = std::mem::take(&mut self.vec);
        if clear_and_cap_vec(&mut vec, MAX_DIRTY_SCRATCH_CAP) {
            park_splice_field(vec, self.epoch, |b| b.capacity() == 0, self.pick);
        }
    }
}
fn take_dirty_vec<T>(min_cap: usize, pick: fn(&mut SpliceClassifyScratch) -> &mut Vec<T>) -> DirtyVecGuard<T> {
    ensure_splice_hooks_registered();
    let epoch = SPLICE_REST_EPOCH.try_with(Cell::get).unwrap_or(0);
    let mut vec = take_splice_field(pick);
    vec.clear();
    if vec.capacity() < min_cap { vec.reserve(min_cap); }
    DirtyVecGuard { vec, epoch, pick }
}
pub(super) fn take_dirty_found() -> DirtyVecGuard<Found> { take_dirty_vec(0, |s| &mut s.dirty_found) }
pub(super) fn take_dirty_paragraphs(min_cap: usize) -> DirtyVecGuard<Paragraph> { take_dirty_vec(min_cap, |s| &mut s.dirty_paragraphs) }

const OUTSIDE_NEAR_PROBE: usize = 64;
const OUTSIDE_EXACT_SCAN_MAX: usize = 512;

/// Bounded O(1) check for whether any waiting (`!is_shaped()`) paragraph remains outside
/// `head_len..tail_start`. Returns `Some(true)` immediately when a near or dyadic probe hits a
/// waiting record, `Some(false)` when the outside slice fits within `OUTSIDE_EXACT_SCAN_MAX`
/// with none waiting, or `None` when proving all-shaped would require a linear scan.
pub(super) fn has_waiting_outside(ps: &[Paragraph], head_len: usize, tail_start: usize) -> Option<bool> {
    let head_lo = head_len.saturating_sub(OUTSIDE_NEAR_PROBE);
    if ps[head_lo..head_len].iter().rev().any(|p| !p.is_shaped()) {
        return Some(true);
    }
    let tail_hi = (tail_start + OUTSIDE_NEAR_PROBE).min(ps.len());
    if ps[tail_start..tail_hi].iter().any(|p| !p.is_shaped()) {
        return Some(true);
    }
    let tail_len = ps.len().saturating_sub(tail_start);
    if head_len + tail_len <= OUTSIDE_EXACT_SCAN_MAX {
        return Some(
            ps[..head_lo].iter().any(|p| !p.is_shaped())
                || ps[tail_hi..].iter().any(|p| !p.is_shaped()),
        );
    }
    if head_lo > 0 {
        let hi = head_lo - 1;
        for idx in [0, hi / 4, hi / 2, hi - hi / 4] {
            if !ps[idx].is_shaped() {
                return Some(true);
            }
        }
    }
    let rem_tail = ps.len().saturating_sub(tail_hi);
    if rem_tail > 0 {
        let span = rem_tail - 1;
        for idx in [tail_hi + span / 4, tail_hi + span / 2, tail_hi + span - span / 4, ps.len() - 1] {
            if !ps[idx].is_shaped() {
                return Some(true);
            }
        }
    }
    None
}

/// Maximum number of dirty-region newlines eligible for bounded run-classification probing in
/// [`TextSystem::try_splice_paragraphs`] when `dirty_newlines >= eager_edit_newline_cap(...)`.
pub(in crate::paragraphs) const CLASSIFIED_SPLICE_MAX_NEWLINES: usize = 64;

/// Maximum dirty-region byte length eligible for bounded run-classification probing in
/// [`TextSystem::try_splice_paragraphs`].
pub(in crate::paragraphs) const CLASSIFIED_SPLICE_MAX_BYTES: usize = 16 * 1024;

/// Maximum number of dirty-region newlines that [`TextSystem::try_splice_paragraphs`] may shape
/// eagerly before checking whether any pasted lines qualify for lazy deferral.
///
/// For editable, non-`by_line` fields at a definite positive width (`max_width > 0.0`) outside
/// narrow min-content mode, `key_paragraphs` shapes up to `EAGER_START + EAGER_END` (28) lines
/// (`0..=27` newlines) eagerly with zero deferred runs, so falling back at `LAZY_MIN` (8) only
/// rebuilds the paragraph list without deferring any lines.
pub(in crate::paragraphs) fn eager_edit_newline_cap(
    spec: &TextInput<'_>,
    input: bool,
    max_width: Option<f32>,
    ascii: Option<&AsciiLine>,
) -> usize {
    if input
        && !spec.by_line
        && max_width.is_some_and(|w| w > 0.0)
        && (spec.wrap_anywhere || ascii.is_none_or(|a| !a.narrow(max_width)))
    {
        EAGER_START + EAGER_END
    } else {
        LAZY_MIN
    }
}

/// Whether a dirty edit at or above [`eager_edit_newline_cap`] may run a bounded
/// `key_paragraphs(..., probe_runs)` classification pass to stay on the O(dirty) splice path
/// (including bounded deferred waiting runs).
#[inline]
pub(super) fn can_classify_eager_splice(
    spec: &TextInput<'_>,
    max_width: Option<f32>,
    dirty_newlines: usize,
    dirty_bytes: usize,
) -> bool {
    !spec.by_line
        && max_width.is_some_and(|w| w.is_finite() && w > 0.0)
        && dirty_newlines <= CLASSIFIED_SPLICE_MAX_NEWLINES
        && dirty_bytes <= CLASSIFIED_SPLICE_MAX_BYTES
}

/// Whether a splice may replace an `old_mid` slice containing unshaped waiting records.
///
/// Always permits single-line waiting records (`p.lines == 1`) in editable non-zero-width fields,
/// and also permits packed waiting runs (`p.lines > 1`) in editable non-`by_line` fields at a
/// definite positive finite width when total waiting lines in `old_mid` fit within
/// [`CLASSIFIED_SPLICE_MAX_NEWLINES`].
pub(super) fn can_splice_waiting_old_mid(
    spec: &TextInput<'_>,
    input: bool,
    max_width: Option<f32>,
    old_mid: &[Paragraph],
) -> bool {
    if !input || !max_width.is_none_or(|w| w > 0.0) {
        return false;
    }
    let allow_packed_runs = !spec.by_line && max_width.is_some_and(|w| w.is_finite() && w > 0.0);
    let mut waiting_lines = 0usize;
    let mut has_packed = false;
    for p in old_mid {
        if p.is_shaped() {
            continue;
        }
        if p.lines > 1 {
            if !allow_packed_runs {
                return false;
            }
            has_packed = true;
        }
        waiting_lines = waiting_lines.saturating_add(p.lines as usize);
    }
    !has_packed || waiting_lines <= CLASSIFIED_SPLICE_MAX_NEWLINES
}

/// Narrows the `FixedWrapCache` invalidation range to the enclosing edited line(s) via
/// [`layout::rebreak_reuse::snap_wrap_edit`] when splicing pure waiting input rows with no layout
/// spans, no convergence extension, an empty wrap stage, and a matching byte delta.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_splice_wrap_edit(
    content: &str,
    prev_content: Option<&lazy::LazyContent>,
    old_len: usize,
    input: bool,
    old_mid_len: usize,
    old_mid_waiting: usize,
    layout_spans_empty: bool,
    converged_steps: usize,
    wrap_stage_empty: bool,
    at: usize,
    t_old: usize,
    t_new: usize,
    delta: isize,
    edit_old: (usize, usize),
) -> (usize, usize, usize) {
    if !(input
        && old_mid_len > 0
        && old_mid_waiting == old_mid_len
        && layout_spans_empty
        && converged_steps == 0
        && wrap_stage_empty
        && t_new <= content.len()
        && t_old.checked_add_signed(delta) == Some(t_new))
    {
        return (at, t_old, t_new);
    }
    let narrowed @ (lo, hi_old, hi_new) =
        layout::rebreak_reuse::snap_wrap_edit(content, at, t_old, t_new, delta, edit_old);
    if narrowed == (at, t_old, t_new) {
        return narrowed;
    }
    // Verify the retained prefix/suffix bytes inside the packed record match `prev_content` so an
    // unreported mutation outside `edit_old` falls back to full-record invalidation instead of
    // leaving stale wrap metrics. In dual-splice step 2 (`Preverified`), `prev_content` still
    // holds `D0` while `old_len` and `(at, lo, hi_old, t_old)` are in `D1 = D0 + delta1`, so
    // shifting by `old.len() - old_len` maps strictly past edit 1 back into `D0`.
    let Some(old) = prev_content else {
        return (at, t_old, t_new);
    };
    let Some(shift) = isize::try_from(old.len())
        .ok()
        .and_then(|o| isize::try_from(old_len).ok().and_then(|l| o.checked_sub(l)))
    else {
        return (at, t_old, t_new);
    };
    let bytes = content.as_bytes();
    let pre_ok = lo == at
        || at
            .checked_add_signed(shift)
            .zip(lo.checked_add_signed(shift))
            .is_some_and(|(os, oe)| old.bytes_eq(os..oe, &bytes[at..lo]));
    let suf_ok = hi_old == t_old
        || hi_old
            .checked_add_signed(shift)
            .zip(t_old.checked_add_signed(shift))
            .is_some_and(|(os, oe)| old.bytes_eq(os..oe, &bytes[hi_new..t_new]));
    if pre_ok && suf_ok { narrowed } else { (at, t_old, t_new) }
}

/// Splits boundary packed waiting run(s) exceeding [`CLASSIFIED_SPLICE_MAX_NEWLINES`] around the
/// byte edit `e_lo..e_hi` (with replacement `ins_slice`) without mutating `laid`, preserving
/// untouched prefix/suffix lines as packed waiting runs.
pub(super) fn maybe_split_large_waiting_for_edit(
    laid: &ParagraphLayout,
    e_lo: usize,
    e_hi: usize,
    ins_slice: &str,
    family_features_hash: u64,
) -> Option<ParagraphLayout> {
    if e_lo > e_hi
        || ins_slice.len() > CLASSIFIED_SPLICE_MAX_BYTES
        || count_newlines(ins_slice.as_bytes()) > CLASSIFIED_SPLICE_MAX_NEWLINES
    {
        return None;
    }
    let is_oversized = |p: &Paragraph| {
        !p.is_shaped() && p.is_run() && p.lines as usize > CLASSIFIED_SPLICE_MAX_NEWLINES
    };
    let mut out: Option<ParagraphLayout> = None;
    let h = laid.partition_point_start_byte_le(e_lo).saturating_sub(1);
    if let Some(rp) = laid.paragraph(h)
        && is_oversized(rp.raw)
    {
        let (rs, re) = (rp.start_byte(), rp.end_byte());
        let lo = e_lo.clamp(rs, re);
        let hi = e_hi.clamp(lo, re);
        out = lazy::split_waiting_run_in_layout(laid, h, lo, hi, CLASSIFIED_SPLICE_MAX_NEWLINES, family_features_hash);
    }
    let cur = out.as_ref().unwrap_or(laid);
    if let Some(last) = cur.partition_point_start_byte_le(e_hi).checked_sub(1)
        && let Some(rp) = cur.paragraph(last)
        && is_oversized(rp.raw)
    {
        let (rs, re) = (rp.start_byte(), rp.end_byte());
        let lo = e_lo.clamp(rs, re);
        let hi = e_hi.clamp(lo, re);
        if let Some(split) = lazy::split_waiting_run_in_layout(cur, last, lo, hi, CLASSIFIED_SPLICE_MAX_NEWLINES, family_features_hash) {
            out = Some(split);
        }
    }
    out
}

/// Attempts to split an oversized packed waiting run touched by a single-splice edit and returns
/// the narrowed [`ReuseBounds`] when the resulting slice passes [`can_splice_waiting_old_mid`].
#[allow(clippy::too_many_arguments)]
pub(super) fn try_split_for_single_splice(
    prev_ref: &ParagraphLayout,
    spec: &TextInput<'_>,
    input: bool,
    max_width: Option<f32>,
    layout_spans_empty: bool,
    bounds: ReuseBounds,
    start_flow: Flow,
    family_features_hash: u64,
) -> Option<(ParagraphLayout, ReuseBounds)> {
    if !input || spec.by_line || !layout_spans_empty || !max_width.is_some_and(|w| w.is_finite() && w > 0.0) {
        return None;
    }
    let content = spec.content;
    let bytes = content.as_bytes();
    let new_len = bytes.len();
    let (e_lo, e_hi) = bounds.edit_old;
    let e_new_hi = e_hi.checked_add_signed(bounds.byte_delta)?;
    if e_lo > e_hi || e_lo > e_new_hi || e_new_hi > new_len || !content.is_char_boundary(e_lo) || !content.is_char_boundary(e_new_hi) {
        return None;
    }
    let split = maybe_split_large_waiting_for_edit(prev_ref, e_lo, e_hi, &content[e_lo..e_new_hi], family_features_hash)?;
    let ps = &split.paragraphs;
    let h = split.partition_point_start_byte_le(e_lo).saturating_sub(1);
    let t = split.partition_point_start_byte_le(e_hi);
    if h >= t || t > ps.len() || !can_splice_waiting_old_mid(spec, input, max_width, &ps[h..t]) {
        return None;
    }
    let at = if h > 0 {
        let prev_end = split.paragraph(h - 1)?.end_byte();
        let next_start = split.paragraph_start_byte(h)?;
        if prev_end >= new_len || next_start > new_len || !content.is_char_boundary(prev_end) || !content.is_char_boundary(next_start) || next_line_start(bytes, prev_end) != next_start {
            return None;
        }
        next_start
    } else {
        0
    };
    let dirty_end = if t < ps.len() {
        let tp = split.paragraph(t)?;
        let t_new = tp.start_byte().checked_add_signed(bounds.byte_delta)?;
        let t_end_new = tp.end_byte().checked_add_signed(bounds.byte_delta)?;
        if t_new < 1 || t_new > new_len || t_end_new > new_len || bytes[t_new - 1] != b'\n' || !content.is_char_boundary(t_new) || !content.is_char_boundary(t_end_new) {
            return None;
        }
        let sep = if t_new >= 2 && bytes.get(t_new - 2) == Some(&b'\r') { 2 } else { 1 };
        t_new.checked_sub(sep)?
    } else {
        new_len
    };
    if dirty_end < at || !content.is_char_boundary(dirty_end) {
        return None;
    }
    let entering = t.checked_sub(1).map_or(start_flow, |i| ps[i].flow());
    Some((split, ReuseBounds { head_len: h, tail_start: t, byte_delta: bounds.byte_delta, entering, certified: bounds.certified, edit_old: bounds.edit_old }))
}

pub(super) struct SplicedLazyCtx<'a, 'b> {
    pub(super) spec: &'a TextInput<'b>,
    pub(super) scale: f32,
    pub(super) max_width: Option<f32>,
    pub(super) whole: u64,
    pub(super) cache_key: u64,
    pub(super) style_key: u64,
    pub(super) forced: Option<Flow>,
    pub(super) start_flow: Flow,
    pub(super) layout_spans: &'a [Span],
    pub(super) layout_disjoint: bool,
    pub(super) last_paragraphs: Option<&'a ParagraphLayout>,
    pub(super) prev_id: types::ParagraphLayoutId,
    pub(super) new_id: types::ParagraphLayoutId,
    pub(super) prev_para_len: usize,
    pub(super) new_para_len: usize,
    pub(super) old_len: usize,
    pub(super) new_len: usize,
    pub(super) prev_was_settled: bool,
    pub(super) prev_has_shaped: bool,
    pub(super) old_mid_all_shaped: bool,
    pub(super) prev_cost_units: u32,
    pub(super) prev_cost_shaped: Option<(usize, usize)>,
    pub(super) old_mid_shaped_bytes: usize,
    pub(super) old_mid_shaped_count: usize,
    pub(super) new_mid_shaped_bytes: usize,
    pub(super) new_mid_shaped_count: usize,
    pub(super) mid_has_blank: bool,
    pub(super) any_tail_rebroken: bool,
    pub(super) still_waiting: bool,
    pub(super) next_waiting: Option<usize>,
    pub(super) new_mid_has_fw: bool,
    pub(super) allow_fw: bool,
    pub(super) wrap_edit: (usize, usize, usize),
    pub(super) epoch_start: u64,
    pub(super) stamped_epoch: u64,
    pub(super) family_features_hash: u64,
}

/// Computes exact `(old_bytes, old_count, new_bytes, new_count, ambiguous)` for replacing
/// `old_mid` with `new_mid` when `outside_blank_addr` is a blank `Rc<BrokenParagraph>` pointer
/// proven to survive immediately outside `old_mid` (`head_len - 1` or `tail_start`).
///
/// Any `Rc<BrokenParagraph>` present in both `prev` and `next` (either matching
/// `outside_blank_addr` or retained verbatim across `old_mid` and `new_mid`) contributes `(0, 0)`
/// net delta regardless of `Rc::strong_count`, keeping `Enter` / `Backspace` on shared blanks
/// strictly O(1) without scanning `paragraphs`.
pub(super) fn mid_shaped_cost_delta(
    old_mid: &[Paragraph],
    new_mid: &[Paragraph],
    outside_blank_addr: Option<usize>,
) -> (usize, usize, usize, usize, bool) {
    let (mut old_bytes, mut old_count) = (0usize, 0usize);
    let (mut new_bytes, mut new_count) = (0usize, 0usize);
    if old_mid.len() <= 16 && new_mid.len() <= 16 {
        for old_p in old_mid {
            if !old_p.is_shaped() { continue; }
            if old_p.extra.is_some() { return (0, 0, 0, 0, true); }
            if Rc::strong_count(&old_p.layout) == 1 {
                old_bytes += old_p.byte_len();
                old_count += 1;
                continue;
            }
            let addr = Rc::as_ptr(&old_p.layout).addr();
            let persistent = outside_blank_addr == Some(addr)
                || new_mid.iter().any(|np| np.is_shaped() && Rc::as_ptr(&np.layout).addr() == addr && np.byte_len() == old_p.byte_len());
            if !persistent { return (0, 0, 0, 0, true); }
        }
        for (idx, np) in new_mid.iter().enumerate() {
            if !np.is_shaped() { continue; }
            if np.extra.is_some() { return (0, 0, 0, 0, true); }
            if Rc::strong_count(&np.layout) == 1 {
                new_bytes += np.byte_len();
                new_count += 1;
                continue;
            }
            let addr = Rc::as_ptr(&np.layout).addr();
            let persistent = outside_blank_addr == Some(addr)
                || old_mid.iter().any(|op| op.is_shaped() && Rc::as_ptr(&op.layout).addr() == addr && op.byte_len() == np.byte_len());
            if persistent || new_mid[..idx].iter().any(|p| p.is_shaped() && Rc::as_ptr(&p.layout).addr() == addr) {
                continue;
            }
            let k_in_new = new_mid[idx..].iter().filter(|q| q.is_shaped() && Rc::as_ptr(&q.layout).addr() == addr).count();
            if Rc::strong_count(&np.layout) == k_in_new {
                new_bytes += np.byte_len();
                new_count += 1;
            } else {
                return (0, 0, 0, 0, true);
            }
        }
        return (old_bytes, old_count, new_bytes, new_count, false);
    }

    // Large replacement path (`> 16` records): strictly O(|old_mid| + |new_mid|) via pooled `FxHashMap`s.
    with_shared_maps(|new_shared, old_shared| {
        for np in new_mid {
            if !np.is_shaped() { continue; }
            if np.extra.is_some() { return (0, 0, 0, 0, true); }
            let sc = Rc::strong_count(&np.layout);
            if sc == 1 {
                new_bytes += np.byte_len();
                new_count += 1;
            } else {
                let addr = Rc::as_ptr(&np.layout).addr();
                let blen = np.byte_len();
                let entry = new_shared.entry(addr).or_insert((0, blen, sc));
                if entry.1 != blen { return (0, 0, 0, 0, true); }
                entry.0 += 1;
            }
        }
        for old_p in old_mid {
            if !old_p.is_shaped() { continue; }
            if old_p.extra.is_some() { return (0, 0, 0, 0, true); }
            if Rc::strong_count(&old_p.layout) == 1 {
                old_bytes += old_p.byte_len();
                old_count += 1;
            } else {
                let addr = Rc::as_ptr(&old_p.layout).addr();
                let blen = old_p.byte_len();
                let persistent = outside_blank_addr == Some(addr)
                    || new_shared.get(&addr).is_some_and(|&(_, nb, _)| nb == blen);
                if !persistent || *old_shared.entry(addr).or_insert(blen) != blen {
                    return (0, 0, 0, 0, true);
                }
            }
        }
        for (&addr, &(k_in_new, blen, sc)) in new_shared.iter() {
            let persistent = outside_blank_addr == Some(addr)
                || old_shared.get(&addr).is_some_and(|&ob| ob == blen);
            if persistent {
                continue;
            }
            if sc == k_in_new {
                new_bytes += blen;
                new_count += 1;
            } else {
                return (0, 0, 0, 0, true);
            }
        }
        (old_bytes, old_count, new_bytes, new_count, false)
    })
}

#[inline]
fn checked_next_shaped(
    base: Option<(usize, usize)>,
    old_bytes: usize,
    old_count: usize,
    new_bytes: usize,
    new_count: usize,
) -> Option<(usize, usize)> {
    let (pb, pc) = base?;
    let sb = pb.checked_sub(old_bytes)?.checked_add(new_bytes)?;
    let sc = pc.checked_sub(old_count)?.checked_add(new_count)?;
    Some((sb, sc))
}

#[inline]
fn checked_settled_cost_u32(para_len: usize, sb: usize, sc: usize) -> Option<u32> {
    let meta = u64::try_from(para_len)
        .ok()?
        .checked_mul(size_of::<Paragraph>() as u64)?
        .div_ceil(64);
    let cost_u64 = u64::try_from(sb)
        .ok()?
        .checked_add(u64::try_from(sc.saturating_sub(1)).ok()?.checked_mul(32)?)?
        .checked_add(meta)?;
    (cost_u64 > 0 && cost_u64 < u64::from(u32::MAX)).then_some(cost_u64 as u32)
}

/// Completes lazy state, `waiting_stats`, `cost_stats`, `Keyed::cost_shaped`, and
/// `Keyed::cost_units` across all four splice transitions (`Settled -> Settled`,
/// `Settled -> Lazy`, `Lazy -> Lazy`, and `Lazy -> Settled`) in O(1) whenever
/// `!mid_has_blank && !any_tail_rebroken`, leaving `cost_units == 0` to self-heal otherwise.
pub(super) fn finish_spliced_lazy(
    ctx: SplicedLazyCtx<'_, '_>,
    keyed: &Keyed,
    prev_lazy_rc: Option<Rc<Lazy>>,
    verified_lazy_content: Option<lazy::LazyContent>,
    probe_ascii: Option<Rc<AsciiLine>>,
    wrap_stage: lazy::WrapStage,
) -> Option<Rc<Lazy>> {
    let content = ctx.spec.content;
    let can_o1_cost = !ctx.mid_has_blank && !ctx.any_tail_rebroken && ctx.new_len <= u32::MAX as usize;
    let base_shaped = match prev_lazy_rc.as_deref() {
        Some(lz) => (lz.cost_stats.0 == ctx.prev_id).then_some((lz.cost_stats.1, lz.cost_stats.2)),
        None => ctx.prev_cost_shaped,
    };
    let next_shaped = can_o1_cost
        .then(|| {
            checked_next_shaped(
                base_shaped,
                ctx.old_mid_shaped_bytes,
                ctx.old_mid_shaped_count,
                ctx.new_mid_shaped_bytes,
                ctx.new_mid_shaped_count,
            )
        })
        .flatten();
    let next_waiting_stats = match ctx.next_waiting {
        Some(wr) if wr > 0 => (ctx.new_id, wr),
        _ => (types::ParagraphLayoutId::next(), 0),
    };

    if ctx.still_waiting {
        let next_cost_stats = match next_shaped {
            Some((sb, sc)) => {
                keyed.cost_units.set(1);
                keyed.cost_shaped.set(Some((sb, sc)));
                (ctx.new_id, sb, sc)
            }
            None => (types::ParagraphLayoutId::next(), 0, 0),
        };
        if let Some(mut lz) = prev_lazy_rc {
            let next_content = verified_lazy_content.unwrap_or_else(|| {
                lazy::LazyContent::whole(
                    keyed.content.clone().unwrap_or_else(|| Rc::from(content)),
                )
            });
            let next_spans = keyed.spans.clone().unwrap_or_else(|| {
                if lz.spans.is_empty() { lz.spans.clone() } else { Rc::from(&[][..]) }
            });
            let lz_mut = Rc::make_mut(&mut lz);
            lz_mut.content = next_content;
            lz_mut.spans = next_spans;
            lz_mut.disjoint_spans = ctx.layout_disjoint;
            lz_mut.cache_key = ctx.cache_key;
            lz_mut.cost_stats = next_cost_stats;
            lz_mut.waiting_stats = next_waiting_stats;
            lz_mut.has_fixed_wrap_runs |= ctx.new_mid_has_fw;
            let prev_wc = lz_mut.wrap_cache.take();
            lz_mut.wrap_cache = lazy::finish_spliced_wrap_cache_with_len(prev_wc, &lz_mut.ascii, ctx.spec, ctx.scale, ctx.max_width, ctx.style_key, ctx.allow_fw && ctx.layout_spans.is_empty(), ctx.old_len, ctx.new_len, ctx.wrap_edit, ctx.epoch_start, ctx.stamped_epoch, ctx.family_features_hash, wrap_stage);
            return Some(lz);
        }
        let ascii = probe_ascii.expect("Settled -> Lazy splice requires probe_ascii");
        let lazy_content = if let Some(rc) = Keyed::reuse_whole_rc(
            Some(keyed),
            ctx.last_paragraphs,
            None,
            ctx.whole,
            content,
        ) {
            lazy::LazyContent::whole(rc.clone())
        } else {
            lazy::LazyContent::whole(Rc::from(content))
        };
        let spans = keyed.spans.clone().unwrap_or_else(|| {
            if ctx.layout_spans.is_empty() { Rc::from(&[][..]) } else { Rc::from(ctx.layout_spans) }
        });
        let wrap_cache = lazy::finish_spliced_wrap_cache_with_len(None, &ascii, ctx.spec, ctx.scale, ctx.max_width, ctx.style_key, ctx.allow_fw && ctx.layout_spans.is_empty(), ctx.old_len, ctx.new_len, ctx.wrap_edit, ctx.epoch_start, ctx.stamped_epoch, ctx.family_features_hash, wrap_stage);
        return Some(Rc::new(Lazy {
            content: lazy_content,
            spans,
            disjoint_spans: ctx.layout_disjoint,
            style: ctx.spec.style,
            scale: ctx.scale,
            wrap_anywhere: ctx.spec.wrap_anywhere,
            cache_key: ctx.cache_key,
            style_key: ctx.style_key,
            forced: ctx.forced,
            start_flow: ctx.start_flow,
            element_features: Box::from(ctx.spec.element_features),
            mono_tab_columns: ctx.spec.mono_tab_columns,
            byte_order: ctx.spec.is_byte_order(),
            redacted: ctx.spec.redacted,
            has_fixed_wrap_runs: ctx.new_mid_has_fw,
            ascii,
            cost_stats: next_cost_stats,
            waiting_stats: next_waiting_stats,
            wrap_cache,
        }));
    }

    if let Some((sb, sc)) = next_shaped
        && let Some(cost_u32) = checked_settled_cost_u32(ctx.new_para_len, sb, sc)
    {
        keyed.cost_units.set(cost_u32);
        keyed.cost_shaped.set(Some((sb, sc)));
    } else if ctx.prev_was_settled
        && ctx.old_mid_all_shaped
        && can_o1_cost
        && (ctx.old_mid_shaped_count > 0 || ctx.prev_has_shaped)
        && ctx.old_len <= u32::MAX as usize
        && let Some(cost) = ParagraphLayout::try_settled_splice_cache_cost(
            ctx.prev_cost_units,
            ctx.prev_para_len,
            ctx.new_para_len,
            ctx.old_mid_shaped_bytes,
            ctx.old_mid_shaped_count,
            ctx.new_mid_shaped_bytes,
            ctx.new_mid_shaped_count,
        )
    {
        keyed.cost_units.set(cost as u32);
    }
    None
}

#[cfg(test)]
#[path = "classify_fast_tests.rs"]
mod fast_tests;
