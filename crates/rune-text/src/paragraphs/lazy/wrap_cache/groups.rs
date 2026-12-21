//! Compact 0-ULP break-group width encoding, evaluation, staging, and copy-on-write slab storage
//! for [`super::FixedWrapCache`] (`Part of #7351`).

#![forbid(unsafe_code)]

use std::rc::Rc;
use std::sync::Arc;

use crate::layout::cache::CacheLease;

use super::super::super::Flow;
use super::super::fixed_wrap::{PROP_WRAP_MAX_BYTES, is_soft_wrap_before};
use super::super::{AsciiLine, AsciiPairCache, FixedWrapCfg, FixedWrapMetrics, advance_waiting_y};
use super::rows::CHUNK_ROWS;
use super::stage::{GroupStage, GroupTag};
use super::FIXED_WRAP_ROW_MAX_BYTES;

/// Minimum source-row byte length eligible for compact break-group width caching.
pub(crate) const GROUP_MIN_BYTES: usize = 48;
/// Maximum encoded `u16` words stored for a single source row (`0..=1023`).
pub(super) const MAX_ROW_GROUP_WORDS: usize = 1023;

/// Value-based stamp key distinguishing exact break-group width encodings.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum BreakGroupPlanKey {
    Proportional { table_addr: usize, unit_px_bits: u32, space_unit: u16, max_exact_units: u32, wrap_anywhere: bool },
    FixedCell { cell_bits: u32 },
}

/// Exact integer-unit scaling plan for 0-ULP cross-width break-group measurement.
#[derive(Copy, Clone, Debug)]
pub(in crate::paragraphs) enum BreakGroupPlan {
    Proportional { table_addr: usize, unit_px: f32, unit_px_bits: u32, space_unit: u16, max_exact_units: u32, wrap_anywhere: bool },
    FixedCell { cell: f32, cell_bits: u32 },
}

impl BreakGroupPlan {
    /// Returns the exact 0-ULP break-group plan for `(ascii, fw)`, or `None` when the
    /// configuration cannot guarantee bit-exact integer-unit accumulation.
    ///
    /// Proportional `wrap_anywhere` is eligible because `measure_break_groups` returns `None`
    /// whenever any group's non-space width exceeds `avail` (falling back to ordinary byte-level
    /// emergency-break measurement) and folds the widest non-space group width into `w_lo`.
    #[inline]
    pub(in crate::paragraphs) fn from_ascii_cfg(ascii: &AsciiLine, fw: FixedWrapCfg) -> Option<Self> {
        if !ascii.all_positive || fw.hang.is_some() { return None; }
        if fw.proportional {
            let plan = ascii.shape_plan.as_ref()?;
            if plan.letter_spacing != 0.0 || plan.word_spacing != 0.0 { return None; }
            let unit_px = plan.px_scale;
            if !(unit_px.is_normal() && unit_px > 0.0) { return None; }
            let unit_px_bits = unit_px.to_bits();
            let sig = (unit_px_bits & 0x7F_FFFF) | 0x80_0000;
            let odd = sig >> sig.trailing_zeros();
            let max_exact_units = 0xFF_FFFF / odd;
            let max_px = (max_exact_units as f32) * unit_px;
            if !(max_px.is_finite() && max_px >= 1024.0) { return None; }
            let raw_space = plan.table.base_x_advance(b' ');
            if raw_space <= 0 { return None; }
            let space_unit = u16::try_from(raw_space).ok()?;
            Some(Self::Proportional { table_addr: Arc::as_ptr(&plan.table).addr(), unit_px, unit_px_bits, space_unit, max_exact_units, wrap_anywhere: fw.wrap_anywhere })
        } else {
            if fw.wrap_anywhere || !ascii.fixed_pitch || ascii.kern.is_some() { return None; }
            let cell = ascii.advance[0];
            if !(cell.is_finite() && cell > 0.0) { return None; }
            let cell_bits = cell.to_bits();
            ascii.advance.iter().all(|a| a.to_bits() == cell_bits).then_some(Self::FixedCell { cell, cell_bits })
        }
    }

    #[inline]
    pub(super) const fn key(self) -> BreakGroupPlanKey {
        match self {
            Self::Proportional { table_addr, unit_px_bits, space_unit, max_exact_units, wrap_anywhere, .. } => {
                BreakGroupPlanKey::Proportional { table_addr, unit_px_bits, space_unit, max_exact_units, wrap_anywhere }
            }
            Self::FixedCell { cell_bits, .. } => BreakGroupPlanKey::FixedCell { cell_bits },
        }
    }

    #[inline]
    const fn space_unit(self) -> u16 {
        match self { Self::Proportional { space_unit, .. } => space_unit, Self::FixedCell { .. } => 1 }
    }
}

/// Pass-local prefix sums `sums[n] = sums[n - 1] + cell` reproducing sequential `f32`
/// fixed-cell addition to 0 ULP on demand (bounded to `FIXED_WRAP_ROW_MAX_BYTES + 1`).
#[derive(Default)]
pub(in crate::paragraphs) struct MonoCellSums {
    cell_bits: u32,
    sums: Vec<f32>,
}

impl MonoCellSums {
    #[inline]
    fn get(&mut self, cell: f32, cell_bits: u32, n: u32) -> Option<f32> {
        let idx = n as usize;
        if idx > FIXED_WRAP_ROW_MAX_BYTES { return None; }
        if self.cell_bits != cell_bits || self.sums.is_empty() {
            self.cell_bits = cell_bits;
            self.sums.clear();
            self.sums.push(0.0_f32);
        }
        if idx >= self.sums.len() {
            self.sums.reserve(idx + 1 - self.sums.len());
            let mut acc = *self.sums.last().expect("non-empty prefix sums");
            while self.sums.len() <= idx {
                acc += cell;
                if !acc.is_finite() { return None; }
                self.sums.push(acc);
            }
        }
        let v = self.sums[idx];
        v.is_finite().then_some(v)
    }
}

#[inline]
fn push_group_token(non_ws: u32, ws: u32, space_unit: u16, out: &mut Vec<u16>) -> Option<()> {
    if (non_ws == 0 && ws == 0) || non_ws > u32::from(u16::MAX) || ws > u32::from(u16::MAX) { return None; }
    let su = u32::from(space_unit);
    if non_ws <= 0x7FFF && (ws == 0 || ws == su) {
        if out.len() + 1 > MAX_ROW_GROUP_WORDS { return None; }
        let tok = (non_ws as u16) | (((ws != 0) as u16) << 15);
        debug_assert_ne!(tok, 0);
        out.push(tok);
    } else {
        if out.len() + 3 > MAX_ROW_GROUP_WORDS { return None; }
        out.extend_from_slice(&[0, non_ws as u16, ws as u16]);
    }
    Some(())
}

/// Compile-time soft-wrap decision table for printable ASCII pairs `(bytes[i - 1], bytes[i])` in
/// `0x20..0x7f`: `0` = no break, `1` = break, `2` = depends on `bytes[i - 2]` (fall back to
/// `is_soft_wrap_before`). Probes `None` against `b'Z'`, `b'0'`, `b' '`, and `b'-'`; the
/// exhaustive 857,375-triple test in `groups_tests.rs` guards against future
/// `chromium_break_override` rules depending on another `before_before` class.
static PLAIN: [[u8; 95]; 95] = {
    const PROBES: [u8; 4] = [b'Z', b'0', b' ', b'-'];
    let mut t = [[0u8; 95]; 95];
    let mut a = 0usize;
    while a < 95 {
        let mut b = 0usize;
        while b < 95 {
            let (left, right) = (a as u8 + 0x20, b as u8 + 0x20);
            let base = is_soft_wrap_before(&[left, right], 1);
            let mut varies = false;
            let mut p = 0usize;
            while p < PROBES.len() {
                if is_soft_wrap_before(&[PROBES[p], left, right], 2) != base {
                    varies = true;
                    break;
                }
                p += 1;
            }
            t[a][b] = if varies { 2 } else { base as u8 };
            b += 1;
        }
        a += 1;
    }
    t
};

/// Fast printable-ASCII soft-wrap check equivalent to `is_soft_wrap_before(bytes, i)` when
/// `i > 0` and both `bytes[i - 1]` and `bytes[i]` lie in `0x20..0x7f`.
#[inline]
pub(super) fn pair_break(bytes: &[u8], i: usize) -> bool {
    debug_assert!(
        i > 0
            && i < bytes.len()
            && (0x20..0x7f).contains(&bytes[i - 1])
            && (0x20..0x7f).contains(&bytes[i])
    );
    let code = PLAIN[(bytes[i - 1] - 0x20) as usize][(bytes[i] - 0x20) as usize];
    code == 1 || (code == 2 && is_soft_wrap_before(bytes, i))
}

/// Encodes one eligible LTR printable-ASCII tab-free source row into compact `u16` break-group
/// tokens in `out`, returning `false` (and clearing `out`) fail-closed if any invariant fails.
#[allow(clippy::too_many_arguments)]
pub(in crate::paragraphs) fn encode_break_groups(
    plan: BreakGroupPlan, fw: FixedWrapCfg, ascii: &AsciiLine, bytes: &[u8],
    flow: Flow, has_tab: bool, validated: bool, pairs: Option<&AsciiPairCache>, out: &mut Vec<u16>,
) -> bool {
    out.clear();
    if bytes.len() < GROUP_MIN_BYTES
        || bytes.len() > FIXED_WRAP_ROW_MAX_BYTES
        || (fw.proportional && bytes.len() > PROP_WRAP_MAX_BYTES)
        || flow != Flow::Ltr || has_tab || !ascii.all_positive
        || (!validated && !fw.can_defer_printable(ascii, bytes))
    {
        return false;
    }
    let shape_plan = match plan {
        BreakGroupPlan::Proportional { table_addr, wrap_anywhere, .. } if fw.proportional && wrap_anywhere == fw.wrap_anywhere => {
            ascii.shape_plan.as_ref().filter(|sp| Arc::as_ptr(&sp.table).addr() == table_addr)
        }
        BreakGroupPlan::FixedCell { cell_bits, .. } if !fw.proportional && !fw.wrap_anywhere && ascii.advance[0].to_bits() == cell_bits => None,
        _ => return false,
    };
    if fw.proportional && shape_plan.is_none() { return false; }
    let unit_table = shape_plan.and_then(|sp| pairs.and_then(|c| c.unit_table(sp, bytes, !validated)));
    let space_unit = plan.space_unit();
    let (mut non_ws, mut ws, mut seen_ws) = (0u32, 0u32, false);
    for (i, &b) in bytes.iter().enumerate() {
        if !(0x20..0x7f).contains(&b) { out.clear(); return false; }
        if i > 0 && pair_break(bytes, i) {
            if push_group_token(non_ws, ws, space_unit, out).is_none() { out.clear(); return false; }
            (non_ws, ws, seen_ws) = (0, 0, false);
        }
        let adv = match shape_plan {
            Some(sp) => {
                let raw = if sp.has_kern && let Some(&nb) = bytes.get(i + 1) {
                    if !(0x20..0x7f).contains(&nb) { out.clear(); return false; }
                    if let Some(ut) = unit_table {
                        ut.pair_advance(b, nb)
                    } else {
                        sp.table.base_x_advance(b).checked_add(sp.table.pair_delta(b, nb)).unwrap_or(0)
                    }
                } else {
                    sp.table.base_x_advance(b)
                };
                if raw <= 0 { out.clear(); return false; }
                raw as u32
            }
            None => 1,
        };
        if b == b' ' {
            seen_ws = true;
            let Some(sum) = ws.checked_add(adv) else { out.clear(); return false; };
            ws = sum;
        } else {
            if seen_ws { out.clear(); return false; }
            let Some(sum) = non_ws.checked_add(adv) else { out.clear(); return false; };
            non_ws = sum;
        }
    }
    if push_group_token(non_ws, ws, space_unit, out).is_none() || out.is_empty() {
        out.clear();
        return false;
    }
    true
}

#[inline]
fn units_to_px(plan: BreakGroupPlan, units: u32, mono_sums: &mut MonoCellSums) -> Option<f32> {
    match plan {
        BreakGroupPlan::Proportional { unit_px, max_exact_units, .. } => {
            if units > max_exact_units { return None; }
            let px = (units as f32) * unit_px;
            px.is_finite().then_some(px)
        }
        BreakGroupPlan::FixedCell { cell, cell_bits } => mono_sums.get(cell, cell_bits, units),
    }
}

/// Evaluates cached break-group `words` at wrap width `avail`, matching
/// `FixedWrapCfg::measure_validated_bytes` to 0 ULP, or returns `None` to fail closed.
pub(in crate::paragraphs) fn measure_break_groups(
    plan: BreakGroupPlan, words: &[u16], avail: f32, line_h: f32, mono_sums: &mut MonoCellSums,
) -> Option<FixedWrapMetrics> {
    if words.is_empty() || !(avail.is_finite() && avail > 0.0) { return None; }
    let wrap_anywhere = matches!(plan, BreakGroupPlan::Proportional { wrap_anywhere: true, .. });
    let space_unit = u32::from(plan.space_unit());
    let (mut width, mut full_width, mut lines) = (0.0_f32, 0.0_f32, 0u32);
    let (mut w_lo, mut w_hi, mut valid) = (0.0_f32, f32::INFINITY, true);
    let (mut has_group, mut line_units, mut line_ws, mut cur_fit_req) = (false, 0u32, 0u32, 0.0_f32);
    let mut idx = 0usize;
    while idx < words.len() {
        let tok = words[idx];
        let (non_ws, ws) = if tok != 0 {
            idx += 1;
            (u32::from(tok & 0x7FFF), if tok & 0x8000 != 0 { space_unit } else { 0 })
        } else {
            if idx + 2 >= words.len() { return None; }
            let pair = (u32::from(words[idx + 1]), u32::from(words[idx + 2]));
            idx += 3;
            pair
        };
        if non_ws == 0 && ws == 0 { return None; }
        let word_end = line_units.checked_add(non_ws)?;
        let word_end_px = units_to_px(plan, word_end, mono_sums)?;
        if wrap_anywhere && non_ws > 0 {
            let non_ws_px = if has_group { units_to_px(plan, non_ws, mono_sums)? } else { word_end_px };
            if non_ws_px > avail { return None; }
            w_lo = w_lo.max(non_ws_px);
        }
        if has_group && non_ws > 0 && word_end_px > avail {
            w_lo = w_lo.max(cur_fit_req);
            w_hi = w_hi.min(word_end_px);
            let line_x = units_to_px(plan, line_units, mono_sums)?;
            let hanging = if line_ws == 0 { 0.0_f32 } else { units_to_px(plan, line_ws, mono_sums)? };
            width = width.max(line_x - hanging);
            full_width = full_width.max(line_x);
            lines = lines.saturating_add(1);
            let next_units = non_ws.checked_add(ws)?;
            units_to_px(plan, next_units, mono_sums)?;
            (line_units, line_ws, cur_fit_req, has_group) = (next_units, ws, 0.0_f32, true);
        } else {
            if has_group && non_ws > 0 { cur_fit_req = cur_fit_req.max(word_end_px); }
            let next_units = word_end.checked_add(ws)?;
            if ws != 0 { units_to_px(plan, next_units, mono_sums)?; }
            line_units = next_units;
            line_ws = if non_ws > 0 { ws } else { line_ws.checked_add(ws)? };
            has_group = true;
        }
    }
    if has_group {
        let line_x = units_to_px(plan, line_units, mono_sums)?;
        w_lo = w_lo.max(cur_fit_req);
        let hanging = if line_ws == 0 {
            0.0_f32
        } else {
            if line_x <= avail { w_lo = w_lo.max(line_x); } else { valid = false; }
            let ca = units_to_px(plan, line_ws, mono_sums)?;
            ca - (ca - ca.min(line_x - avail).max(0.0))
        };
        width = width.max(line_x - hanging);
        full_width = full_width.max(line_x);
        lines = lines.saturating_add(1);
    }
    let lines = lines.max(1);
    let (out_lo, out_hi) = if valid && avail >= w_lo && avail < w_hi { (w_lo, w_hi) } else { (f32::INFINITY, 0.0) };
    let height = advance_waiting_y(0.0, lines, line_h) as f32;
    Some(FixedWrapMetrics { height, widths: [width, full_width], lines, has_tab: false, w_lo: out_lo, w_hi: out_hi })
}

/// Shared accounting root for a lineage of copy-on-write `ChunkedRows` siblings.
pub(super) struct WrapLineage {
    live_bytes: std::cell::Cell<usize>,
    #[cfg_attr(not(test), allow(dead_code))]
    lease: CacheLease,
}

#[inline] pub(super) const fn lineage_box_bytes() -> usize { (2 * size_of::<usize>()).saturating_add(size_of::<WrapLineage>()) }

impl WrapLineage {
    pub(super) fn new() -> Rc<Self> {
        let base = lineage_box_bytes();
        let mut lease = CacheLease::default();
        lease.set(base);
        Rc::new(Self { live_bytes: std::cell::Cell::new(base), lease })
    }

    #[inline] pub(super) fn add(&self, delta: usize) { self.live_bytes.set(self.live_bytes.get().saturating_add(delta)); }
    #[cfg(test)] #[inline] pub(super) fn live_bytes(&self) -> usize { self.live_bytes.get() }
    #[inline] pub(super) fn sub(&self, delta: usize) {
        let cur = self.live_bytes.get();
        debug_assert!(cur >= delta, "WrapLineage live_bytes underflow: cur={cur}, delta={delta}");
        self.live_bytes.set(cur.saturating_sub(delta));
    }
    #[cfg(test)] #[inline] pub(super) fn header_lease_bytes(&self) -> usize { self.lease.bytes() }
}

/// Immutable-when-shared break-group word slab referenced by a `RowChunk` (cloned in `O(1)` across
/// width-resize updates and byte-offset shifts).
pub(super) struct GroupBlock {
    offs: [u16; CHUNK_ROWS + 1],
    lineage: Rc<WrapLineage>,
    #[cfg_attr(not(test), allow(dead_code))]
    lease: CacheLease,
    words: Box<[u16]>,
}

#[inline]
pub(super) const fn group_block_bytes(word_len: usize) -> usize {
    (2 * size_of::<usize>()).saturating_add(size_of::<GroupBlock>()).saturating_add(word_len.saturating_mul(size_of::<u16>()))
}

impl GroupBlock {
    pub(super) fn alloc(offs: [u16; CHUNK_ROWS + 1], words: Box<[u16]>, lineage: &Rc<WrapLineage>) -> Rc<Self> {
        debug_assert!(!words.is_empty());
        let bytes = group_block_bytes(words.len());
        let mut lease = CacheLease::default();
        lease.set(bytes);
        lineage.add(bytes);
        Rc::new(Self { offs, lineage: Rc::clone(lineage), lease, words })
    }

    #[inline] pub(super) fn heap_bytes(&self) -> usize { group_block_bytes(self.words.len()) }
    #[cfg(test)] #[inline] pub(super) fn lease_bytes(&self) -> usize { self.lease.bytes() }

    #[inline]
    pub(super) fn row_words(&self, idx: usize) -> &[u16] {
        debug_assert!(idx < CHUNK_ROWS);
        &self.words[usize::from(self.offs[idx])..usize::from(self.offs[idx + 1])]
    }
}

impl Drop for GroupBlock {
    fn drop(&mut self) { self.lineage.sub(self.heap_bytes()); }
}

/// Parallel break-group storage for `RowStorage::Flat` (`0` heap bytes until a row stores groups).
#[derive(Default)]
pub(super) struct FlatGroups {
    offs: Vec<u32>,
    words: Vec<u16>,
}

impl FlatGroups {
    #[inline] pub(super) const fn empty() -> Self { Self { offs: Vec::new(), words: Vec::new() } }
    #[inline] pub(super) fn is_empty(&self) -> bool { self.words.is_empty() }

    #[inline]
    pub(super) fn heap_bytes(&self) -> usize {
        self.offs.capacity().saturating_mul(size_of::<u32>())
            .saturating_add(self.words.capacity().saturating_mul(size_of::<u16>()))
    }

    #[inline]
    pub(super) fn row_words(&self, idx: usize) -> &[u16] {
        if self.offs.is_empty() { return &[]; }
        debug_assert!(idx + 1 < self.offs.len());
        &self.words[self.offs[idx] as usize..self.offs[idx + 1] as usize]
    }

    pub(super) fn clone_exact(&self) -> Self {
        if self.words.is_empty() { return Self::empty(); }
        let (mut offs, mut words) = (Vec::new(), Vec::new());
        offs.reserve_exact(self.offs.len());
        offs.extend_from_slice(&self.offs);
        words.reserve_exact(self.words.len());
        words.extend_from_slice(&self.words);
        Self { offs, words }
    }

    #[inline]
    pub(super) fn shrink_to_fit(&mut self) {
        if self.words.is_empty() {
            if self.offs.capacity() > 0 { self.offs = Vec::new(); }
            if self.words.capacity() > 0 { self.words = Vec::new(); }
        } else {
            self.offs.shrink_to_fit();
            self.words.shrink_to_fit();
        }
    }

    pub(super) fn from_rows_exact<'a>(row_count: usize, mut get: impl FnMut(usize) -> &'a [u16], group_budget: usize) -> Self {
        let offs_bytes = row_count.saturating_add(1).saturating_mul(size_of::<u32>());
        if row_count == 0 || offs_bytes >= group_budget { return Self::empty(); }
        let max_words = (group_budget - offs_bytes) / size_of::<u16>();
        let mut total_words = 0usize;
        for i in 0..row_count {
            let w = get(i);
            if !w.is_empty() && total_words.saturating_add(w.len()) <= max_words { total_words += w.len(); }
        }
        if total_words == 0 { return Self::empty(); }
        let (mut offs, mut words) = (Vec::new(), Vec::new());
        offs.reserve_exact(row_count + 1);
        words.reserve_exact(total_words);
        offs.push(0u32);
        for i in 0..row_count {
            let w = get(i);
            if !w.is_empty() && words.len().saturating_add(w.len()) <= max_words { words.extend_from_slice(w); }
            offs.push(words.len() as u32);
        }
        Self { offs, words }
    }

    /// Moves `groups.words` directly into [`FlatGroups`] when staged ranges are contiguously packed,
    /// avoiding a transient duplicate word buffer; falls back to bounded copy when reordered.
    pub(super) fn from_staged_packed(groups: GroupStage, row_count: usize, group_budget: usize, on_peak: impl FnOnce(usize)) -> Self {
        let stage_bytes = groups.allocated_bytes();
        let GroupStage { tags, mut words } = groups;
        if row_count == 0 || words.is_empty() {
            on_peak(stage_bytes);
            return Self::empty();
        }
        let offs_bytes = row_count.saturating_add(1).saturating_mul(size_of::<u32>());
        let (mut cursor, mut packed) = (0usize, true);
        for i in 0..row_count {
            let t = tags.get(i).copied().unwrap_or(GroupTag::NONE);
            if t.is_none() { continue; }
            if t.is_keep() || (t.raw() as u32 as usize) != cursor { packed = false; break; }
            cursor = cursor.saturating_add((t.raw() >> 32) as usize);
        }
        if packed && cursor > 0 && stage_bytes.saturating_add(offs_bytes) <= group_budget {
            let (mut offs, mut cur) = (Vec::new(), 0u32);
            offs.reserve_exact(row_count + 1);
            offs.push(0u32);
            for i in 0..row_count {
                let t = tags.get(i).copied().unwrap_or(GroupTag::NONE);
                if !t.is_none() { cur = cur.saturating_add((t.raw() >> 32) as u32); }
                offs.push(cur);
            }
            on_peak(stage_bytes.saturating_add(offs.capacity().saturating_mul(size_of::<u32>())));
            drop(tags);
            words.truncate(cursor);
            words.shrink_to_fit();
            let fg = Self { offs, words };
            return if fg.heap_bytes() <= group_budget { fg } else { Self::empty() };
        }
        let fg = Self::from_rows_exact(row_count, |i| tags.get(i).copied().unwrap_or(GroupTag::NONE).slice(&words), group_budget.saturating_sub(stage_bytes));
        on_peak(stage_bytes.saturating_add(fg.heap_bytes()));
        fg
    }
}

/// Bounded streaming builder for [`FlatGroups`] used during sorted flat merges.
pub(super) struct FlatGroupsBuilder {
    offs: Vec<u32>,
    words: Vec<u16>,
    max_rows: usize,
    max_words: usize,
}

impl FlatGroupsBuilder {
    pub(super) fn new(max_rows: usize, group_budget: usize) -> Self {
        let offs_bytes = max_rows.saturating_add(1).saturating_mul(size_of::<u32>());
        let max_words = if max_rows == 0 || offs_bytes >= group_budget { 0 } else { (group_budget - offs_bytes) / size_of::<u16>() };
        Self { offs: Vec::new(), words: Vec::new(), max_rows, max_words }
    }

    #[inline]
    pub(super) fn heap_bytes(&self) -> usize {
        self.offs.capacity().saturating_mul(size_of::<u32>()).saturating_add(self.words.capacity().saturating_mul(size_of::<u16>()))
    }

    #[inline] pub(super) fn push(&mut self, row_idx: usize, w: &[u16]) { self.push_bounded(row_idx, w, usize::MAX); }

    #[inline]
    pub(super) fn push_bounded(&mut self, row_idx: usize, w: &[u16], avail_total: usize) {
        if self.max_words == 0 { return; }
        let offs_bytes = self.max_rows.saturating_add(1).saturating_mul(size_of::<u32>());
        let max_w = self.max_words.min(avail_total.saturating_sub(offs_bytes) / size_of::<u16>());
        let needed = self.words.len().saturating_add(w.len());
        if !w.is_empty() && needed <= max_w && offs_bytes <= avail_total {
            if self.offs.is_empty() {
                self.offs.reserve_exact(self.max_rows + 1);
                self.offs.resize(row_idx + 1, 0);
            }
            if needed > self.words.capacity() {
                let cur = self.words.capacity();
                let next = if cur == 0 { 64.max(needed) } else { cur.saturating_mul(2).max(needed) }.min(max_w);
                self.words.reserve_exact(next - self.words.len());
            }
            self.words.extend_from_slice(w);
        }
        if !self.offs.is_empty() { self.offs.push(self.words.len() as u32); }
    }

    pub(super) fn finish(mut self, final_rows: usize, group_budget: usize) -> FlatGroups {
        if self.words.is_empty() || final_rows == 0 { return FlatGroups::empty(); }
        debug_assert_eq!(self.offs.len(), final_rows + 1);
        self.offs.shrink_to_fit();
        self.words.shrink_to_fit();
        let fg = FlatGroups { offs: self.offs, words: self.words };
        if fg.heap_bytes() <= group_budget { fg } else { FlatGroups::empty() }
    }
}
