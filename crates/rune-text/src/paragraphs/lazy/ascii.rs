//! Measured printable-ASCII line metrics and GPOS pair-kerning lookup for deferred waiting runs.

#![forbid(unsafe_code)]

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::VecDeque;
use std::sync::Arc;

use crate::engine::ascii_table::{AsciiShapeTable, UNBOUNDED_ADVANCE};
use crate::fonts::blob::FontBlob;

/// Maximum byte length accepted by the static `!can_shape` upper-bound check so cumulative `f32`
/// rounding in `line_break` stays orders of magnitude below `fits_one_line`'s 3% headroom.
const MAX_FALLBACK_BOUND_BYTES: usize = 65_536;
const MAX_FALLBACK_CACHE_ENTRIES: usize = 64;
const MAX_FALLBACK_CACHE_BYTES: usize = 16 * 1024;
const MAX_FALLBACK_CACHE_LINE_BYTES: usize = 512;

use super::super::*;

/// Minimum cumulative scanned byte length across `key_paragraphs` calls sharing an
/// [`AsciiPairCache`] before materializing the dense `95 x 95` ASCII pair-advance table.
pub(in crate::paragraphs) const PAIR_TABLE_MIN_BYTES: usize = 32 * 1024;

#[cfg(test)]
thread_local! {
    static PAIR_TABLE_BUILDS: Cell<usize> = const { Cell::new(0) };
    static UNIT_PAIR_TABLE_BUILDS: Cell<usize> = const { Cell::new(0) };
    static FALLBACK_SHAPE_CALLS: Cell<usize> = const { Cell::new(0) };
}

#[cfg(test)]
pub(in crate::paragraphs) fn take_pair_table_builds() -> usize {
    PAIR_TABLE_BUILDS.with(|c| c.replace(0))
}

#[cfg(test)]
pub(crate) fn take_unit_pair_table_builds() -> usize {
    UNIT_PAIR_TABLE_BUILDS.with(|c| c.replace(0))
}

#[cfg(test)]
pub(super) fn take_fallback_shape_calls() -> usize {
    FALLBACK_SHAPE_CALLS.with(|c| c.replace(0))
}

/// Dense `95 x 95` table of `char_advance(0x20 + s1, Some(0x20 + s2))` values (plus the
/// `95`-entry tail row for `next == None`) in device pixels, allocated directly on the heap to
/// avoid a 36 KiB stack temporary on Windows.
pub(super) struct AsciiPairTable {
    entries: Box<[[f32; 95]; 95]>,
    tail: [f32; 95],
}

impl AsciiPairTable {
    fn new(ascii: &AsciiLine) -> Option<Self> {
        if let Some(p) = ascii.shape_plan.as_ref() {
            let mut entries: Box<[[f32; 95]; 95]> =
                vec![[0.0_f32; 95]; 95].into_boxed_slice().try_into().ok()?;
            let mut tail = [0.0_f32; 95];
            for (s1, row) in entries.iter_mut().enumerate() {
                let b1 = 0x20 + s1 as u8;
                let base = p.table.base_x_advance(b1);
                let extra = p.extra_for(b1);
                let t = (base as f32) * p.px_scale + extra;
                tail[s1] = t;
                row.fill(t);
                if p.has_kern {
                    let (rights, deltas) = p.table.kern_row(s1);
                    for (&r, &d) in rights.iter().zip(deltas) {
                        let s2 = r.wrapping_sub(0x20) as usize;
                        if s2 < 95 {
                            row[s2] = ((base + d) as f32) * p.px_scale + extra;
                        }
                    }
                }
            }
            #[cfg(test)]
            PAIR_TABLE_BUILDS.with(|c| c.set(c.get().saturating_add(1)));
            return Some(Self { entries, tail });
        }
        let k = ascii.kern.as_ref()?;
        let mut entries: Box<[[f32; 95]; 95]> =
            vec![[0.0_f32; 95]; 95].into_boxed_slice().try_into().ok()?;
        let zero_kern = 0.0_f32 * k.px_scale;
        for (s1, row) in entries.iter_mut().enumerate() {
            let base = ascii.advance[s1];
            row.fill(base + zero_kern);
            let (rights, deltas) = k.table.kern_row(s1);
            for (&r, &d) in rights.iter().zip(deltas) {
                let s2 = r.wrapping_sub(0x20) as usize;
                if s2 < 95 {
                    row[s2] = base + (d as f32) * k.px_scale;
                }
            }
        }
        #[cfg(test)]
        PAIR_TABLE_BUILDS.with(|c| c.set(c.get().saturating_add(1)));
        Some(Self { entries, tail: ascii.advance })
    }

    #[inline]
    pub(super) fn advance(&self, b: u8, next: Option<u8>) -> f32 {
        let s1 = (b - 0x20) as usize;
        match next {
            Some(nb) => self.entries[s1][(nb - 0x20) as usize],
            None => self.tail[s1],
        }
    }
}

/// Dense `95 x 95` table of integer font-unit advances `base_x_advance(b1) + pair_delta(b1, b2)`
/// (with `0` recording integer overflow so callers reject non-positive results), allocated directly
/// on the heap to avoid a 36 KiB stack temporary on Windows.
pub(in crate::paragraphs) struct AsciiUnitPairTable {
    table: Arc<AsciiShapeTable>,
    entries: Box<[[i32; 95]; 95]>,
}

impl AsciiUnitPairTable {
    fn new(sp: &AsciiShapePlan) -> Option<Self> {
        let mut entries: Box<[[i32; 95]; 95]> =
            vec![[0_i32; 95]; 95].into_boxed_slice().try_into().ok()?;
        for (s1, row) in entries.iter_mut().enumerate() {
            let b1 = 0x20 + s1 as u8;
            let base = sp.table.base_x_advance(b1);
            row.fill(base);
            let (rights, deltas) = sp.table.kern_row(s1);
            for (&b2, &d) in rights.iter().zip(deltas) {
                let s2 = b2.wrapping_sub(0x20) as usize;
                if s2 < 95 {
                    row[s2] = base.checked_add(d).unwrap_or(0);
                }
            }
        }
        #[cfg(test)]
        UNIT_PAIR_TABLE_BUILDS.with(|c| c.set(c.get().saturating_add(1)));
        Some(Self { table: Arc::clone(&sp.table), entries })
    }

    #[inline]
    pub(in crate::paragraphs) fn pair_advance(&self, b1: u8, b2: u8) -> i32 {
        self.entries[(b1 - 0x20) as usize][(b2 - 0x20) as usize]
    }
}

/// Pass-scoped lazy cache for [`AsciiPairTable`] and [`AsciiUnitPairTable`], materialized once
/// cumulative non-min-content scanned bytes reach [`PAIR_TABLE_MIN_BYTES`] and dropped when the
/// layout pass returns.
#[derive(Default)]
pub(crate) struct AsciiPairCache {
    scanned_bytes: Cell<usize>,
    cell: OnceCell<Option<AsciiPairTable>>,
    unit_cell: OnceCell<Option<AsciiUnitPairTable>>,
}

impl AsciiPairCache {
    /// Adds `len` scanned bytes to this pass's byte budget.
    #[inline]
    pub(in crate::paragraphs) fn add_scan_bytes(&self, len: usize) {
        self.scanned_bytes.set(self.scanned_bytes.get().saturating_add(len));
    }

    /// Returns the materialized exact `95 x 95` pair-advance table (plus `tail` row) once
    /// cumulative scanned bytes reach [`PAIR_TABLE_MIN_BYTES`] for a kerned [`AsciiShapePlan`].
    #[inline]
    pub(super) fn exact_table(&self, ascii: &AsciiLine) -> Option<&AsciiPairTable> {
        let plan = ascii.shape_plan.as_ref()?;
        if !plan.has_kern || self.scanned_bytes.get() < PAIR_TABLE_MIN_BYTES {
            return None;
        }
        self.cell.get_or_init(|| AsciiPairTable::new(ascii)).as_ref()
    }

    /// Returns the materialized `95 x 95` integer font-unit pair-advance table for `sp` once
    /// cumulative scanned bytes reach [`PAIR_TABLE_MIN_BYTES`] and `sp.has_kern` is set.
    #[inline]
    pub(in crate::paragraphs) fn unit_table(
        &self,
        sp: &AsciiShapePlan,
        bytes: &[u8],
        printable_known: bool,
    ) -> Option<&AsciiUnitPairTable> {
        if !sp.has_kern || self.scanned_bytes.get() < PAIR_TABLE_MIN_BYTES {
            return None;
        }
        let table = if let Some(entry) = self.unit_cell.get() {
            entry.as_ref()?
        } else {
            if !printable_known && !printable(bytes) {
                return None;
            }
            self.unit_cell.get_or_init(|| AsciiUnitPairTable::new(sp)).as_ref()?
        };
        Arc::ptr_eq(&table.table, &sp.table).then_some(table)
    }

    #[cfg(test)]
    pub(super) fn cached_pair(&self, b1: u8, b2: u8) -> Option<f32> {
        let table = self.cell.get()?.as_ref()?;
        Some(table.entries[(b1 - 0x20) as usize][(b2 - 0x20) as usize])
    }

    #[cfg(test)]
    pub(in crate::paragraphs) fn cached_unit_pair(&self, b1: u8, b2: u8) -> Option<i32> {
        let table = self.unit_cell.get()?.as_ref()?;
        Some(table.pair_advance(b1, b2))
    }
}

/// HarfRust-audited eligibility for zero-shape 0-ULP streaming ASCII line breaking.
pub(crate) enum AsciiFastBreak {
    /// Unkerned fixed-pitch face where every printable ASCII byte is eligible with no GSUB
    /// ligature or contextual fallback pairs.
    Unconditional,
    /// Unkerned fixed-pitch face with an `AsciiShapeTable` carrying partial `eligible_mask`
    /// coverage or GSUB fallback/context masks; every line must pass
    /// `AsciiShapeTable::can_shape`.
    Guarded(std::sync::Arc<crate::engine::ascii_table::AsciiShapeTable>),
    /// Not eligible for zero-shape streaming breaking (missing table, proportional, or kerned).
    Ineligible,
}

/// Exact GPOS/kern lookup table and device-pixel scale (`font_size / upem`) for an [`AsciiLine`].
pub(crate) struct AsciiKern {
    pub(crate) table: std::sync::Arc<crate::engine::ascii_table::AsciiShapeTable>,
    pub(crate) px_scale: f32,
}

#[derive(Default)]
struct FallbackAdvanceCache {
    entries: VecDeque<(Box<[u8]>, Rc<[f32]>, f32)>,
    bytes: usize,
}

impl FallbackAdvanceCache {
    fn get(&self, key: &[u8]) -> Option<(Rc<[f32]>, f32)> {
        self.entries.iter().find(|(k, _, _)| k.as_ref() == key).map(|(_, a, w)| (Rc::clone(a), *w))
    }

    fn insert(&mut self, key: &[u8], advs: &Rc<[f32]>, line_adv: f32) {
        if key.len() > MAX_FALLBACK_CACHE_LINE_BYTES { return; }
        let cost = key.len() + advs.len() * std::mem::size_of::<f32>();
        while self.entries.len() >= MAX_FALLBACK_CACHE_ENTRIES || self.bytes + cost > MAX_FALLBACK_CACHE_BYTES {
            let Some((k, a, _)) = self.entries.pop_front() else { break };
            self.bytes -= k.len() + a.len() * std::mem::size_of::<f32>();
        }
        self.bytes += cost;
        self.entries.push_back((Box::from(key), Rc::clone(advs), line_adv));
    }
}

/// Face and feature snapshot retained behind `OnceCell<ShaperData>` with a bounded advance
/// cache so offscreen horizontal queries (hit-test, caret, selection) on deferred single-line
/// `!can_shape` rows resolve exact shaped cluster advances without shaping during layout.
pub(super) struct AsciiFallbackFace {
    blob: FontBlob,
    index: u32,
    font_size: f32,
    features: Box<[rune_font::Feature]>,
    shaper_data: OnceCell<rune_font::ShaperData>,
    adv_cache: RefCell<FallbackAdvanceCache>,
}

impl AsciiFallbackFace {
    #[inline]
    pub(super) fn new(blob: FontBlob, index: u32, font_size: f32, features: Box<[rune_font::Feature]>) -> Self {
        Self { blob, index, font_size, features, shaper_data: OnceCell::new(), adv_cache: RefCell::new(FallbackAdvanceCache::default()) }
    }

    fn shape_ltr_advances(&self, bytes: &[u8], plan: &AsciiShapePlan, budget: Option<&mut usize>) -> Option<(Rc<[f32]>, f32)> {
        let n = bytes.len();
        if n == 0 || u32::try_from(n).is_err() { return None; }
        let hit = self.adv_cache.borrow().get(bytes);
        if let Some(hit) = hit {
            if let Some(rem) = budget { *rem = rem.saturating_sub(1); }
            return Some(hit);
        }
        if let Some(rem) = budget {
            if *rem == 0 { return None; }
            *rem -= 1;
        }
        #[cfg(test)]
        FALLBACK_SHAPE_CALLS.with(|c| c.set(c.get() + 1));
        let font_ref = rune_font::FontRef::from_index(self.blob.data(), self.index).ok()?;
        let data = self.shaper_data.get_or_init(|| rune_font::ShaperData::new(&font_ref));
        let inst = rune_font::ShaperInstance::from_coords(&font_ref, plan.table.normalized_coords());
        let shaper = data.shaper(&font_ref).instance(Some(&inst)).build();
        let mut buf = rune_font::UnicodeBuffer::default();
        buf.set_cluster_level(rune_font::BufferClusterLevel::MonotoneCharacters);
        buf.reserve(n);
        for (i, &b) in bytes.iter().enumerate() { buf.add(char::from(b), i as u32); }
        buf.set_direction(rune_font::Direction::LeftToRight);
        buf.set_script(rune_font::tags::LATN);
        let opts = rune_font::ShapeOptions::new().features(&self.features).point_size(Some(self.font_size));
        let gbuf = shaper.shape(buf, opts);
        let (infos, positions) = (gbuf.glyph_infos(), gbuf.glyph_positions());
        let (mut advs, mut line_adv) = (vec![0.0_f32; n], 0.0_f32);
        let mut emit = |cs: usize, ce: usize, raw_adv: f32| {
            if cs >= ce { return; }
            let atom = raw_adv + plan.extra_for(bytes[cs]);
            line_adv += atom;
            let count = ce - cs;
            advs[cs..ce].fill(if count > 1 { atom / (count as f32) } else { atom });
        };
        if infos.is_empty() {
            emit(0, n, 0.0);
        } else {
            let (mut cur_id, mut cur_start, mut cur_adv) = (infos[0].cluster, 0_usize, 0.0_f32);
            for (gi, gp) in infos.iter().zip(positions) {
                if gi.cluster != cur_id {
                    let end = (gi.cluster as usize).min(n);
                    emit(cur_start, end, cur_adv);
                    (cur_id, cur_start, cur_adv) = (gi.cluster, end, 0.0);
                }
                cur_adv += (gp.x_advance as f32) * plan.px_scale;
            }
            emit(cur_start, n, cur_adv);
        }
        let advs: Rc<[f32]> = Rc::from(advs);
        self.adv_cache.borrow_mut().insert(bytes, &advs, line_adv);
        Some((advs, line_adv))
    }
}

/// Self-verified `AsciiShapeTable` plan reproducing `emit_clean_ascii_slice` advances to 0 ULP
/// (`((base_x_advance + pair_delta) as f32) * px_scale + extra`).
pub(crate) struct AsciiShapePlan {
    pub(crate) table: std::sync::Arc<crate::engine::ascii_table::AsciiShapeTable>,
    pub(crate) px_scale: f32,
    pub(crate) letter_spacing: f32,
    pub(crate) word_spacing: f32,
    pub(crate) has_kern: bool,
    pub(super) face: Option<Box<AsciiFallbackFace>>,
}

impl AsciiShapePlan {
    #[inline]
    pub(super) fn new(
        table: std::sync::Arc<crate::engine::ascii_table::AsciiShapeTable>,
        px_scale: f32,
        letter_spacing: f32,
        word_spacing: f32,
        face: Option<Box<AsciiFallbackFace>>,
    ) -> Option<Self> {
        if !(px_scale.is_finite()
            && px_scale > 0.0
            && letter_spacing.is_finite()
            && word_spacing.is_finite())
        {
            return None;
        }
        let has_kern = table.has_any_kerning();
        Some(Self { table, px_scale, letter_spacing, word_spacing, has_kern, face })
    }

    #[inline]
    pub(crate) fn extra_for(&self, b: u8) -> f32 {
        let mut extra = 0.0_f32;
        if self.letter_spacing != 0.0 {
            extra += self.letter_spacing;
        }
        if self.word_spacing != 0.0 && b == b' ' {
            extra += self.word_spacing;
        }
        extra
    }

    #[inline]
    pub(crate) fn char_advance(&self, b: u8, next: Option<u8>) -> f32 {
        let mut x_adv = self.table.base_x_advance(b);
        if self.has_kern
            && let Some(nb) = next
            && (0x20..0x7f).contains(&nb)
        {
            x_adv += self.table.pair_delta(b, nb);
        }
        (x_adv as f32) * self.px_scale + self.extra_for(b)
    }

    /// Verifies that all `95` tail advances (`next == None`) and all `95 x 95` pair advances
    /// remain finite and strictly positive without `i32` overflow (guarding negative tracking).
    pub(super) fn all_advances_positive(&self) -> bool {
        for s1 in 0..95usize {
            let b1 = 0x20 + s1 as u8;
            let base = self.table.base_x_advance(b1);
            let extra = self.extra_for(b1);
            let tail = (base as f32) * self.px_scale + extra;
            if !(tail.is_finite() && tail > 0.0) {
                return false;
            }
            if self.has_kern {
                let (rights, deltas) = self.table.kern_row(s1);
                for (&r, &d) in rights.iter().zip(deltas) {
                    if (0x20..0x7f).contains(&r) {
                        let Some(sum) = base.checked_add(d) else { return false };
                        let adv = (sum as f32) * self.px_scale + extra;
                        if !(adv.is_finite() && adv > 0.0) {
                            return false;
                        }
                    }
                }
            }
        }
        true
    }
}

/// Advances vertical cursor `y` across `lines` waiting lines of height `line_h`, matching
/// repeated `f64` addition bit-for-bit while short-circuiting to O(1) multiplication on exact
/// integer heights below `2^52`.
#[inline]
pub(in crate::paragraphs) fn advance_waiting_y(mut y: f64, lines: u32, line_h: f32) -> f64 {
    let h = f64::from(line_h);
    if h.fract() == 0.0
        && y.fract() == 0.0
        && y + f64::from(lines) * h < 4_503_599_627_370_496.0
    {
        return y + f64::from(lines) * h;
    }
    for _ in 0..lines {
        y += h;
    }
    y
}

/// Advances vertical cursor `y` across paragraph `p` in `f64`, reading the shaped layout's exact
/// `f64` height so materialized paragraphs agree with [`advance_waiting_y`] to 0 ULP at fractional
/// scales instead of accumulating per-paragraph `f32` rounding. Preserves `f64::from(p.height)`
/// when `p.height` differs from `p.layout.height` (blank `max(line)` floors or interior widget
/// gaps), independent of `waiting_line_h` so styled multi-line paragraphs whose `f64` height
/// rounds to an integer `f32` never drift across `Some(int)` vs `None` callers.
#[inline]
pub(crate) fn advance_paragraph_y(y: f64, p: &Paragraph, waiting_line_h: Option<f32>) -> f64 {
    if p.is_shaped() {
        if p.height.to_bits() == p.layout.height.to_bits() {
            y + p.layout.exact_height()
        } else {
            y + f64::from(p.height)
        }
    } else if let Some(lh) = waiting_line_h {
        advance_waiting_y(y, p.lines, lh)
    } else {
        y + f64::from(p.height)
    }
}

/// One line of printable ASCII in a style: each character's advance and the line's height
/// (device px), read from one shaped line, and an empty layout to stand in for a paragraph not
/// shaped yet.
#[doc(hidden)]
pub struct AsciiLine {
    pub advance: [f32; 95],
    /// The widest character's advance: a line this many times its length that fits needs no sum.
    pub(crate) widest: f32,
    pub height: f32,
    /// Exact unrounded typographic line height of one shaped line (device px).
    pub(crate) line_height: f32,
    /// Distance from line top to alphabetic baseline (`baseline - block_min_coord`, device px).
    pub(crate) over: f32,
    /// Exact unrounded typographic line height of an empty line in this style (device px).
    pub(crate) empty_line_height: f32,
    /// Line-box `[block_min_coord, block_max_coord]` of one shaped line (device px).
    pub(crate) box_bounds: [f32; 2],
    /// Caret/selection vertical bounds `[min, max]` of one shaped line (device px).
    pub(crate) caret_bounds: [f32; 2],
    /// Exact GPOS/kern lookup for ASCII pairs when the face defines kerning.
    pub(crate) kern: Option<AsciiKern>,
    /// Self-verified 0-ULP `AsciiShapeTable` plan for proportional (and kerned) faces.
    pub(crate) shape_plan: Option<AsciiShapePlan>,
    /// HarfRust-audited eligibility for zero-shape streaming ASCII line breaking.
    pub(crate) fast_break: AsciiFastBreak,
    /// True when every printable ASCII character has the same advance (a fixed-pitch face).
    pub fixed_pitch: bool,
    /// True when every printable ASCII character has a finite, strictly positive advance.
    pub(in crate::paragraphs) all_positive: bool,
    /// True when the style's shaped span metrics carry non-zero `letter_spacing`.
    pub(in crate::paragraphs) has_letter_spacing: bool,
    pub(in crate::paragraphs) empty: Rc<BrokenParagraph>,
}

/// Whether every byte of `s` is printable ASCII (`0x20..0x7f`), eight at a time.
pub(in crate::paragraphs) fn printable(s: &[u8]) -> bool {
    let (chunks, rem) = s.as_chunks::<8>();
    for &c in chunks {
        let w = u64::from_le_bytes(c);
        // A byte under 0x20 borrows when 0x20 is taken from it; one at or over 0x7f has its top
        // bit set once 1 is added to it.
        let low = w.wrapping_sub(0x2020_2020_2020_2020) & !w;
        let high = w.wrapping_add(0x0101_0101_0101_0101) | w;
        if (low | high) & 0x8080_8080_8080_8080 != 0 {
            return false;
        }
    }
    rem.iter().all(|b| (0x20..0x7f).contains(b))
}

/// Whether every byte of `s` is printable ASCII (`0x20..0x7f`) or `b'\t'`, returning
/// `Some(has_tab)` on success (eight bytes at a time for tab-free chunks).
#[inline]
pub(crate) fn scan_printable_or_tab(s: &[u8]) -> Option<bool> {
    let mut has_tab = false;
    let (chunks, rem) = s.as_chunks::<8>();
    for &c in chunks {
        let w = u64::from_le_bytes(c);
        let low = w.wrapping_sub(0x2020_2020_2020_2020) & !w;
        let high = w.wrapping_add(0x0101_0101_0101_0101) | w;
        if (low | high) & 0x8080_8080_8080_8080 != 0 {
            for b in c {
                if b == b'\t' {
                    has_tab = true;
                } else if !(0x20..0x7f).contains(&b) {
                    return None;
                }
            }
        }
    }
    for &b in rem {
        if b == b'\t' {
            has_tab = true;
        } else if !(0x20..0x7f).contains(&b) {
            return None;
        }
    }
    Some(has_tab)
}

/// Single-pass scan for `Guarded` tables: returns `Some((has_tab, used_mask))` when every byte of
/// `s` is printable ASCII (`0x20..0x7f`) or `b'\t'` (folding `b'\t'` into `b' '` in
/// `used_mask`), or `None` if any byte lies outside that set.
#[inline]
pub(crate) fn scan_printable_or_tab_mask(s: &[u8]) -> Option<(bool, u128)> {
    let mut has_tab = false;
    let mut mask = 0_u128;
    for &b in s {
        if (0x20..0x7f).contains(&b) {
            mask |= 1_u128 << b;
        } else if b == b'\t' {
            has_tab = true;
            mask |= 1_u128 << b' ';
        } else {
            return None;
        }
    }
    Some((has_tab, mask))
}

#[inline]
fn printable_ascii_mask(bytes: &[u8]) -> Option<u128> {
    let mut mask = 0_u128;
    for &b in bytes {
        if b.wrapping_sub(0x20) >= 95 { return None; }
        mask |= 1_u128 << b;
    }
    Some(mask)
}

/// Whether every byte of `s` is printable ASCII (`0x20..0x7f`) or `b'\t'`.
#[inline]
pub(in crate::paragraphs) fn printable_or_tab(s: &[u8]) -> bool {
    scan_printable_or_tab(s).is_some()
}

/// Device-px advance of a single monospace `\t` widened to `fill` columns, matching
/// `mono_tab_widening_for_keep` and `Prop::WordSpacing`.
#[inline]
pub(in crate::paragraphs) fn tab_advance(cell: f32, scale: f32, fill: u32) -> f32 {
    if fill <= 1 || cell <= 0.0 || !scale.is_finite() || scale <= 0.0 {
        cell
    } else {
        cell + ((fill - 1) as f32 * (cell / scale)) * scale
    }
}

impl AsciiLine {
    /// Whether `bytes` can use the zero-shape streaming ASCII line-breaking path with 0-ULP
    /// `harfrust` parity (matching [`crate::engine::ascii_table::AsciiShapeTable::can_shape`]).
    #[inline]
    pub(crate) fn can_fast_break(
        &self,
        bytes: &[u8],
        used_mask: u128,
        text_is_plain_ascii: bool,
        whole_text: bool,
    ) -> bool {
        match &self.fast_break {
            AsciiFastBreak::Unconditional => true,
            AsciiFastBreak::Guarded(table) => {
                table.can_shape(bytes, used_mask, text_is_plain_ascii, whole_text)
            }
            AsciiFastBreak::Ineligible => false,
        }
    }

    /// Exact device-px advance of printable ASCII byte `b` followed by `next` in LTR order,
    /// matching `emit_clean_ascii_slice` bit-for-bit when a verified `AsciiShapePlan` is present.
    #[doc(hidden)]
    #[inline]
    pub fn exact_char_advance(&self, b: u8, next: Option<u8>) -> f32 {
        self.char_advance(b, next)
    }

    /// Device-px advance of printable ASCII byte `b` followed by `next` in LTR order.
    #[inline]
    pub(crate) fn char_advance(&self, b: u8, next: Option<u8>) -> f32 {
        if !(0x20..0x7f).contains(&b) {
            return 0.0;
        }
        if let Some(p) = self.shape_plan.as_ref() {
            return p.char_advance(b, next);
        }
        let base = self.advance[(b - 0x20) as usize];
        if let Some(next) = next
            && (0x20..0x7f).contains(&next)
            && let Some(k) = self.kern.as_ref()
        {
            base + (k.table.pair_delta(b, next) as f32) * k.px_scale
        } else {
            base
        }
    }

    #[inline]
    fn resolve_pair_table<'a>(
        &self,
        pairs: Option<&'a AsciiPairCache>,
        bytes: &[u8],
        printable_known: bool,
    ) -> Option<Option<&'a AsciiPairTable>> {
        let Some(cache) = pairs else { return Some(None) };
        if cache.scanned_bytes.get() < PAIR_TABLE_MIN_BYTES {
            return Some(None);
        }
        if let Some(entry) = cache.cell.get() {
            return Some(entry.as_ref());
        }
        if !printable_known && !printable(bytes) {
            return None;
        }
        Some(cache.cell.get_or_init(|| AsciiPairTable::new(self)).as_ref())
    }

    /// Whether an ASCII line of summed or bounded advance `width` still fits on one line at
    /// `max_width` with headroom for kerning and ligatures.
    #[inline]
    pub(in crate::paragraphs) fn fits_one_line(width: f32, max_width: Option<f32>) -> bool {
        width.is_finite() && width >= 0.0 && max_width.is_none_or(|m| width * 1.03 + 2.0 <= m)
    }

    /// `words`' height and width when they're printable ASCII that fits on one line at
    /// `max_width`, with room to spare for what kerning and ligatures do to the sum. A line no
    /// wider than `floor` however wide its characters (a wider line beside it, whose width only
    /// a maximum reads) reports `floor`, summing none of them. With `printable_known`, `words`
    /// are known to be printable ASCII already (a line keying read once).
    pub(in crate::paragraphs) fn one_line(
        &self,
        words: &str,
        max_width: Option<f32>,
        floor: f32,
        printable_known: bool,
    ) -> Option<(f32, f32)> {
        self.one_line_with_pairs(words, max_width, floor, printable_known, None)
    }

    #[inline]
    fn shape_table(&self) -> Option<&AsciiShapeTable> {
        if let Some(p) = self.shape_plan.as_ref() { Some(&p.table) }
        else if let Some(k) = self.kern.as_ref() { Some(&k.table) }
        else if let AsciiFastBreak::Guarded(t) = &self.fast_break { Some(t) }
        else { None }
    }

    fn fallback_one_line_width(&self, bytes: &[u8]) -> Option<f32> {
        if bytes.len() > MAX_FALLBACK_BOUND_BYTES { return None; }
        let p = self.shape_plan.as_ref()?;
        let max_adv = p.table.max_x_advance()?;
        let (ls, ws) = (f64::from(p.letter_spacing.max(0.0)), f64::from(p.word_spacing.max(0.0)));
        let (mut units, mut extra) = (0_i64, 0.0_f64);
        for &b in bytes {
            let s = b.wrapping_sub(0x20) as usize;
            if s >= 95 { return None; }
            let a = max_adv[s];
            if a < 0 || a == UNBOUNDED_ADVANCE { return None; }
            units += i64::from(a);
            extra += ls;
            if b == b' ' { extra += ws; }
        }
        let px = (units as f64) * f64::from(p.px_scale) + extra;
        if !(px.is_finite() && px >= 0.0) { return None; }
        let raw = px as f32;
        let w = if f64::from(raw) < px { raw.next_up() } else { raw };
        w.is_finite().then_some(w)
    }

    /// Exact shaped per-byte advances and line advance for a printable ASCII LTR line rejected by
    /// `shape_plan.table.can_shape`; returns `None` when the fast table already matches `rune-font`
    /// or when `budget` reaches zero on a cache miss.
    pub(in crate::paragraphs) fn shaped_ltr_advances(&self, bytes: &[u8], budget: Option<&mut usize>) -> Option<(Rc<[f32]>, f32)> {
        let plan = self.shape_plan.as_ref().filter(|_| !bytes.is_empty())?;
        let face = plan.face.as_deref()?;
        let mask = printable_ascii_mask(bytes)?;
        (!plan.table.can_shape(bytes, mask, true, true)).then(|| face.shape_ltr_advances(bytes, plan, budget))?
    }

    /// Like [`Self::one_line`], reusing a pass-scoped `95 x 95` ASCII pair-advance table from
    /// `pairs` once cumulative scanned bytes reach [`PAIR_TABLE_MIN_BYTES`]. Rows rejected by an
    /// audited `AsciiShapeTable` (`!can_shape`) use its static upper bound (or fail closed `None`).
    pub(in crate::paragraphs) fn one_line_with_pairs(
        &self,
        words: &str,
        max_width: Option<f32>,
        floor: f32,
        printable_known: bool,
        pairs: Option<&AsciiPairCache>,
    ) -> Option<(f32, f32)> {
        let bytes = words.as_bytes();
        let table = self.shape_table();
        if table.is_none() && !matches!(self.fast_break, AsciiFastBreak::Unconditional) {
            return None;
        }
        let bound = words.len() as f32 * self.widest;
        if bound <= floor && Self::fits_one_line(bound, max_width) {
            if let Some(table) = table {
                let mask = printable_ascii_mask(bytes)?;
                if table.can_shape(bytes, mask, true, true) { return Some((self.height, floor)); }
                let w = self.fallback_one_line_width(bytes)?;
                return Self::fits_one_line(w, max_width).then_some((self.height, w));
            }
            if printable_known || printable(bytes) { return Some((self.height, floor)); }
        }
        let Some((&first, rest)) = bytes.split_first() else {
            return Self::fits_one_line(0.0, max_width).then_some((self.height, 0.0));
        };
        let mut left = first.wrapping_sub(0x20) as usize;
        if left >= 95 { return None; }
        let (mut mask, mut w) = (1_u128 << first, 0.0f32);
        if let Some(p) = self.shape_plan.as_ref()
            && p.has_kern
        {
            if rest.is_empty() {
                w = p.char_advance(first, None);
            } else if let Some(t) = self.resolve_pair_table(pairs, bytes, printable_known)? {
                for &b in rest {
                    let right = b.wrapping_sub(0x20) as usize;
                    if right >= 95 { return None; }
                    mask |= 1_u128 << b;
                    w += t.entries[left][right];
                    left = right;
                }
                w += t.tail[left];
            } else {
                let mut prev = first;
                for &b in rest {
                    if b.wrapping_sub(0x20) >= 95 { return None; }
                    mask |= 1_u128 << b;
                    w += p.char_advance(prev, Some(b));
                    prev = b;
                }
                w += p.char_advance(prev, None);
            }
        } else if !rest.is_empty()
            && let Some(k) = self.kern.as_ref()
        {
            if let Some(t) = self.resolve_pair_table(pairs, bytes, printable_known)? {
                for &b in rest {
                    let right = b.wrapping_sub(0x20) as usize;
                    if right >= 95 { return None; }
                    mask |= 1_u128 << b;
                    w += t.entries[left][right];
                    left = right;
                }
                w += t.tail[left];
            } else {
                let mut prev = first;
                for &b in rest {
                    let right = b.wrapping_sub(0x20) as usize;
                    if right >= 95 { return None; }
                    mask |= 1_u128 << b;
                    w += self.advance[left] + (k.table.pair_delta(prev, b) as f32) * k.px_scale;
                    left = right;
                    prev = b;
                }
                w += self.advance[left];
            }
        } else {
            w += self.advance[left];
            for &b in rest {
                let s = b.wrapping_sub(0x20) as usize;
                if s >= 95 { return None; }
                mask |= 1_u128 << b;
                w += self.advance[s];
            }
        }
        if let Some(table) = table && !table.can_shape(bytes, mask, true, true) {
            w = self.fallback_one_line_width(bytes)?;
        }
        Self::fits_one_line(w, max_width).then_some((self.height, w))
    }

    /// Whether `max_width` is a genuine min-content probe (`Some(0.0)`): no line it breaks there
    /// is shown. Positive definite widths that cannot prove a single-line fit must break eagerly.
    pub(in crate::paragraphs) fn narrow(&self, max_width: Option<f32>) -> bool {
        max_width == Some(0.0)
    }

    /// `words` broken at their narrowest, estimated: a line per space-separated word, as wide as
    /// the widest. Only a min-content measure asks, for the width. A word no wider than `floor`
    /// however wide its characters isn't summed, as `one_line` doesn't.
    pub(in crate::paragraphs) fn narrowest(&self, words: &str, floor: f32) -> Option<(f32, f32)> {
        let b = words.as_bytes();
        let (mut lines, mut widest, mut start) = (0usize, floor, 0usize);
        let mut word = |s: usize, e: usize| {
            if e == s {
                return;
            }
            lines += 1;
            if (e - s) as f32 * self.widest > widest {
                widest = widest.max(
                    b[s..e].iter().map(|&c| self.advance[(c - 0x20) as usize]).sum(),
                );
            }
        };
        // Eight bytes at a time: whether all are printable, and where the spaces are.
        let (chunks, rem) = b.as_chunks::<8>();
        let mut at = 0;
        for &c in chunks {
            let w = u64::from_le_bytes(c);
            let (low, high) = (
                w.wrapping_sub(0x2020_2020_2020_2020) & !w,
                w.wrapping_add(0x0101_0101_0101_0101) | w,
            );
            if (low | high) & 0x8080_8080_8080_8080 != 0 {
                return None;
            }
            // A space is a zero byte of `w ^ 0x20..`, flagged exactly (no borrow between bytes).
            let x = w ^ 0x2020_2020_2020_2020;
            let mut spaces = !((x & 0x7f7f_7f7f_7f7f_7f7f)
                .wrapping_add(0x7f7f_7f7f_7f7f_7f7f)
                | x
                | 0x7f7f_7f7f_7f7f_7f7f);
            while spaces != 0 {
                let j = at + (spaces.trailing_zeros() / 8) as usize;
                word(start, j);
                start = j + 1;
                spaces &= spaces - 1;
            }
            at += 8;
        }
        for (k, &c) in rem.iter().enumerate() {
            if !(0x20..0x7f).contains(&c) {
                return None;
            }
            if c == b' ' {
                word(start, at + k);
                start = at + k + 1;
            }
        }
        word(start, b.len());
        Some((self.height * lines.max(1) as f32, widest))
    }
}
