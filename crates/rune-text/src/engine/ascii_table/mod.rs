//! `rune-font`-verified per-`ShapePlan` ASCII shaping fast path (`AsciiShapeTable`).
//!
//! Single-glyph mappings and base advances are probed directly through `rune-font`, while
//! `GSUB`, `GPOS`, `GDEF`, and legacy `kern` tables are statically audited fail-closed in
//! [`audit`] so output matches `rune-font` bit-for-bit (0-ULP). Mixed clean+contextual ASCII
//! runs split dirty spans via [`segment::SegmentPlan`].

#![forbid(unsafe_code)]

mod audit;
mod bounds;
mod bounds_exact;
mod cold;
mod context;
mod face_cache;
mod index;
mod latin1;
mod latin1_ctx;
mod punct;
pub mod segment;
#[cfg(test)]
mod context_tests;
#[cfg(test)]
mod ivar_tests;
#[cfg(test)]
mod kern_csr_tests;
#[cfg(test)]
mod punct_tests;
#[cfg(test)]
mod tests;

use std::num::NonZeroU64;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicU64, Ordering};

use rune_font::audit::{Gdef, Gpos, Gsub};
use rune_font::{
    Direction, F2Dot14, Feature, FontRef, GlyphId, Language, ShapePlan, Shaper, Tag,
    UnicodeBuffer, tags,
};

pub(crate) use bounds::{AdvanceBounds, UNBOUNDED_ADVANCE};
pub(crate) use bounds_exact::ExactMasks;
pub(crate) use context::ContextRuleSet;
pub(crate) use face_cache::FaceAuditCache;
pub(crate) use latin1::{LATIN1_COUNT, Latin1Table, latin1_slot};
pub(in crate::engine) use punct::{PUNCT_BIT_BASE, UiPunctTable};
pub(crate) use punct::{
    PUNCT_CHARS, PUNCT_VIRTUAL_MASK, PunctSeed, UI_PUNCT_COUNT, decode_punct_at, decode_ui_punct_at,
    is_format_ignorable_punct, punct_tok, scan_plain_ascii_or_punct, scan_plain_ascii_or_ui_punct, scan_punct_bits, scan_run_ascii,
};
pub use segment::SegmentPlan;

#[cfg(test)]
thread_local! {
    static PAIR_DELTA_LOOKUPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn take_pair_delta_lookups() -> usize {
    PAIR_DELTA_LOOKUPS.with(|c| c.replace(0))
}

pub(crate) const ASCII_START: u8 = 0x20;
pub(crate) const ASCII_END: u8 = 0x7E;
pub(crate) const ASCII_COUNT: usize = 95;
pub(crate) const SLOT_CR: usize = 95;
pub(crate) const SLOT_LF: usize = 96;
pub(crate) const TOTAL_SLOTS: usize = 97;
pub(crate) const PRINTABLE_MASK: u128 = ((1_u128 << ASCII_COUNT) - 1) << ASCII_START;
pub(crate) const ALL_AUDITED_MASK: u128 = PRINTABLE_MASK | (1_u128 << b'\r') | (1_u128 << b'\n');
/// Minimum eligible printable ASCII bytes (`0x20..=0x7E`, out of 95) required to cache a table;
/// sparser tables miss on almost every run and are cached as ineligible instead.
pub(crate) const MIN_ELIGIBLE_PRINTABLE: u32 = 64;
pub(crate) const MAX_SEGMENT_PAD: u8 = 24;
/// Maximum byte distance between any two bytes matched by a single [`AsciiShapeTable::can_shape`]
/// rejection (`17 - 1 = 16` bytes: `MAX_CTX_BACK + MAX_CTX_REST + MAX_CTX_LOOK`).
///
/// Soundness invariant: `can_shape` checks only contiguous, anchor-free predicates (single-byte
/// `eligible_mask`, 2-byte pairs, and bounded `ContextRule`s, optionally suppressed by exact-ASCII
/// `ignore sub` guards with `back_len <= MAX_CTX_BACK`, `rest_len == 0`, `look_len <= MAX_CTX_LOOK`
/// which can only fail closed at slice edges). If `old` is certified and `new` matches `old`
/// outside `[start, old_end)` / `[start, new_end)`, any new rejection in `new` lies within
/// `MAX_CONTEXT_PAD` bytes on either side of the edit.
pub(crate) const MAX_CONTEXT_PAD: usize =
    context::MAX_CTX_BACK + context::MAX_CTX_REST + context::MAX_CTX_LOOK;

static NEXT_TABLE_ID: AtomicU64 = AtomicU64::new(1);

fn next_table_id() -> Option<NonZeroU64> {
    NEXT_TABLE_ID
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |cur| cur.checked_add(1))
        .ok()
        .and_then(NonZeroU64::new)
}

/// Matches `rune_font`'s final `GlyphPosition` rounding (ties away from zero, saturating).
#[inline]
const fn round_f32_to_i32(x: f32) -> i32 {
    if !x.is_finite() { return 0; }
    if x >= 2_147_483_520.0 { return i32::MAX; }
    if x <= -2_147_483_648.0 { return i32::MIN; }
    if x >= 8_388_608.0 || x <= -8_388_608.0 { return x as i32; }
    let trunc = (x as i32) as f32;
    let frac = x - trunc;
    if frac >= 0.5 { (trunc + 1.0) as i32 } else if frac <= -0.5 { (trunc - 1.0) as i32 } else { trunc as i32 }
}

#[inline]
pub(crate) const fn slot_to_byte(slot: usize) -> u8 {
    match slot { SLOT_CR => b'\r', SLOT_LF => b'\n', _ => ASCII_START + slot as u8 }
}

#[inline]
pub(crate) const fn has_byte(mask: u128, byte: u8) -> bool { (mask & (1_u128 << byte)) != 0 }

/// Precomputed single-bit `u128` masks for ASCII bytes `0..128` (replaces multi-insn `1_u128 << b`).
pub(crate) static ASCII_BIT_LUT: [u128; 128] = {
    let (mut t, mut b) = ([0_u128; 128], 0_usize);
    while b < 128 { t[b] = 1_u128 << b; b += 1; }
    t
};

/// Scans `bytes` in one pass for plain ASCII (`0x20..=0x7E`, `\r`, `\n`), returning its 128-bit
/// presence mask or `None` if any byte lies outside that set.
#[inline]
pub fn scan_plain_ascii(bytes: &[u8]) -> Option<u128> {
    let mut all = 0_u128;
    let chunks = bytes.chunks_exact(4);
    let rem = chunks.remainder();
    for c in chunks {
        let (b0, b1, b2, b3) = (c[0], c[1], c[2], c[3]);
        if (b0 | b1 | b2 | b3) >= 0x80 { return None; }
        all |= ASCII_BIT_LUT[usize::from(b0)] | ASCII_BIT_LUT[usize::from(b1)]
            | ASCII_BIT_LUT[usize::from(b2)] | ASCII_BIT_LUT[usize::from(b3)];
    }
    for &b in rem {
        if b >= 0x80 { return None; }
        all |= ASCII_BIT_LUT[usize::from(b)];
    }
    ((all & !ALL_AUDITED_MASK) == 0).then_some(all)
}

struct BoundsSeed {
    cmap_gids: [GlyphId; ASCII_COUNT],
    gsub_active: Box<[u16]>,
    gsub_nested: Box<[u16]>,
    gpos_active: Box<[u16]>,
}

impl BoundsSeed {
    fn heap_bytes(&self) -> usize {
        std::mem::size_of_val(self)
            + std::mem::size_of_val(&*self.gsub_active)
            + std::mem::size_of_val(&*self.gsub_nested)
            + std::mem::size_of_val(&*self.gpos_active)
    }
}

/// Verified per-`ShapePlan` lookup table guaranteeing 0-ULP equivalence with `rune-font`.
pub struct AsciiShapeTable {
    id: Option<NonZeroU64>,
    pub(crate) eligible_mask: u128,
    /// Subset of `eligible_mask` safe as raw-`cmap` outer pre/post context when shaping sub-runs.
    pub(super) outer_ctx_eligible_mask: u128,
    pub(crate) non_ascii_context_unsafe_mask: u128,
    pub(crate) edge_context_unsafe_mask: u128,
    pub(crate) fallback_first_mask: u128,
    pub(crate) fallback_second_mask: u128,
    pub(super) pair_first_mask: u128,
    pub(super) pair_second_mask: u128,
    pub(crate) fallback_next_mask: [u128; ASCII_COUNT],
    pub(crate) context_rules: Option<Box<ContextRuleSet>>,
    pub(super) closed_anchor_unsafe_mask: u128,
    pub(super) closed_neighbor_unsafe_mask: u128,
    kern_first_mask: u128,
    kern_second_mask: u128,
    glyph_id: [u16; ASCII_COUNT],
    notdef_mask: u128,
    base_x_advance: [i32; ASCII_COUNT],
    advance_bounds: OnceLock<Option<Box<AdvanceBounds>>>,
    bounds_seed: Mutex<Option<Box<BoundsSeed>>>,
    kern_offsets: [u16; ASCII_COUNT + 1],
    kern_right: Box<[u8]>,
    kern_delta: Box<[i32]>,
    kern_dense: Option<Box<[i16; ASCII_COUNT * ASCII_COUNT]>>,
    punct: OnceLock<Option<Box<punct::UiPunctTable>>>,
    normalized_coords: Box<[F2Dot14]>,
    pub(crate) segment_guard: u8,
    pub(crate) segment_pad: u8,
}

impl AsciiShapeTable {
    /// Non-recycled identity for this immutable table (`None` if the counter is exhausted or on
    /// synthetic test tables).
    #[inline]
    pub(crate) fn id(&self) -> Option<NonZeroU64> {
        self.id
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn punct_eligible_mask(&self) -> u16 {
        self.punct.get().and_then(Option::as_deref).map_or(0, |p| p.eligible_mask)
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn is_punct_initialized(&self) -> bool {
        self.punct.get().is_some()
    }

    #[inline]
    pub(in crate::engine) fn ascii_arrays(
        &self,
    ) -> (&[u16; ASCII_COUNT], &[i32; ASCII_COUNT], Option<&[i16; ASCII_COUNT * ASCII_COUNT]>) {
        (&self.glyph_id, &self.base_x_advance, self.kern_dense.as_deref())
    }

    #[inline]
    pub(in crate::engine) fn punct_table(&self) -> Option<&punct::UiPunctTable> {
        self.punct.get().and_then(Option::as_deref)
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn punct_glyph_id(&self, slot: usize) -> u16 {
        self.punct_table().expect("verified UI punctuation table").glyph_id(slot)
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn punct_base_x_advance(&self, slot: usize) -> i32 {
        self.punct_table().expect("verified UI punctuation table").base_x_advance(slot)
    }

    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn pair_delta_or_punct(&self, t1: u8, t2: u8) -> i32 {
        if t1 >= ASCII_START && t2 >= ASCII_START {
            self.pair_delta(t1, t2)
        } else if t1 >= punct::PUNCT_BIT_BASE && t2 >= punct::PUNCT_BIT_BASE {
            self.punct_table().map_or(0, |p| p.pair_delta(t1, t2))
        } else {
            0
        }
    }

    #[inline]
    pub fn glyph_id(&self, byte: u8) -> u16 {
        self.glyph_id[usize::from(byte - ASCII_START)]
    }

    #[inline]
    pub fn base_x_advance(&self, byte: u8) -> i32 {
        self.base_x_advance[usize::from(byte - ASCII_START)]
    }

    /// Sound per-byte upper bound in font units on the advance contributed by each printable ASCII
    /// byte under active `GSUB`/`GPOS` shaping ([`UNBOUNDED_ADVANCE`] marks an unbounded byte), or
    /// `None` when the face cannot be bounded statically.
    #[cfg(test)]
    #[inline]
    pub(crate) fn max_x_advance(&self) -> Option<&[i32; ASCII_COUNT]> {
        self.advance_bounds().map(|b| &b.max)
    }

    /// Sound per-byte lower/upper font-unit advance bounds if already initialized, or `None`.
    #[inline]
    pub(crate) fn advance_bounds(&self) -> Option<&AdvanceBounds> {
        self.advance_bounds.get().and_then(Option::as_deref)
    }

    /// Returns `Some(cached)` when lazy `advance_bounds` has already been resolved (so callers
    /// avoid re-parsing `FontRef`), or `None` when still uninitialized.
    #[inline]
    pub(crate) fn advance_bounds_state(&self) -> Option<Option<&AdvanceBounds>> {
        self.advance_bounds.get().map(Option::as_deref)
    }

    /// Lazily computes and caches `AdvanceBounds` using `font`, dropping its `BoundsSeed` once
    /// initialized and notifying the shaper heap-byte gauge epoch.
    pub(crate) fn advance_bounds_with(&self, font: &FontRef<'_>) -> Option<&AdvanceBounds> {
        let out = self
            .advance_bounds
            .get_or_init(|| init_advance_bounds(self, font))
            .as_deref();
        // Drop `bounds_seed` and bump the epoch under the same lock (single atomic fetch_add, no
        // nested locks) so neither the initializer nor any concurrent waiter can return before
        // `EXACT_MASKS_EPOCH` reflects the completed `advance_bounds` transition.
        let mut guard = self.bounds_seed.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(seed) = guard.take() {
            drop(seed);
            crate::engine::shaper::note_ascii_exact_masks_init();
        }
        out
    }

    #[cfg(test)]
    pub(crate) fn has_bounds_seed(&self) -> bool {
        self.bounds_seed.lock().unwrap_or_else(std::sync::PoisonError::into_inner).is_some()
    }

    /// Returns cached exact-advance masks, computing them lazily on first demand using `font` and
    /// `features` so no extra font reference is held inside `AdvanceBounds`.
    #[inline]
    pub(crate) fn exact_masks(&self, font: &FontRef<'_>, features: &[Feature]) -> Option<&ExactMasks> {
        let bounds = self.advance_bounds_with(font)?;
        Some(bounds.exact_masks.get_or_init(|| {
            bounds_exact::build_exact_masks(font, self, features, bounds.has_pair_value2)
        }))
    }

    #[inline]
    pub fn has_any_kerning(&self) -> bool {
        self.kern_first_mask != 0 && self.kern_second_mask != 0
    }

    #[inline]
    pub fn has_kerning_for(&self, used_mask: u128) -> bool {
        (used_mask & self.kern_first_mask) != 0 && (used_mask & self.kern_second_mask) != 0
    }

    #[inline]
    pub(crate) const fn has_notdef_for(&self, used_mask: u128) -> bool {
        (used_mask & self.notdef_mask) != 0
    }

    #[inline(always)]
    pub fn pair_delta(&self, b1: u8, b2: u8) -> i32 {
        #[cfg(test)]
        PAIR_DELTA_LOOKUPS.with(|c| c.set(c.get().saturating_add(1)));
        let s1 = b1.wrapping_sub(ASCII_START) as usize;
        let s2 = b2.wrapping_sub(ASCII_START) as usize;
        if s1 >= ASCII_COUNT || s2 >= ASCII_COUNT {
            return 0;
        }
        if let Some(dense) = self.kern_dense.as_deref() {
            return i32::from(dense[s1 * ASCII_COUNT + s2]);
        }
        if !has_byte(self.kern_first_mask, b1) {
            return 0;
        }
        self.pair_delta_csr(s1, b2)
    }

    #[cold]
    #[inline(never)]
    fn pair_delta_csr(&self, s1: usize, b2: u8) -> i32 {
        let lo = usize::from(self.kern_offsets[s1]);
        let hi = usize::from(self.kern_offsets[s1 + 1]);
        match self.kern_right[lo..hi].binary_search(&b2) {
            Ok(idx) => self.kern_delta[lo + idx],
            Err(_) => 0,
        }
    }

    /// Returns the sorted `(right_bytes, deltas)` CSR row for printable ASCII slot `s1` (`0..95`).
    #[inline]
    pub(crate) fn kern_row(&self, s1: usize) -> (&[u8], &[i32]) {
        if s1 >= ASCII_COUNT || !has_byte(self.kern_first_mask, ASCII_START + s1 as u8) {
            return (&[], &[]);
        }
        let lo = usize::from(self.kern_offsets[s1]);
        let hi = usize::from(self.kern_offsets[s1 + 1]);
        (&self.kern_right[lo..hi], &self.kern_delta[lo..hi])
    }

    #[inline]
    pub const fn segment_guard(&self) -> u8 {
        self.segment_guard
    }

    #[inline]
    pub fn normalized_coords(&self) -> &[F2Dot14] {
        &self.normalized_coords
    }

    pub fn heap_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + std::mem::size_of_val(&*self.kern_right)
            + std::mem::size_of_val(&*self.kern_delta)
            + self.kern_dense.as_deref().map_or(0, std::mem::size_of_val)
            + std::mem::size_of_val(&*self.normalized_coords)
            + self.punct.get().and_then(Option::as_deref).map_or(0, punct::UiPunctTable::heap_bytes)
            + self.context_rules.as_deref().map_or(0, ContextRuleSet::heap_bytes)
            + match self.advance_bounds.get() {
                Some(opt) => opt.as_deref().map_or(0, AdvanceBounds::heap_bytes),
                None => self.bounds_seed.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_deref().map_or(0, BoundsSeed::heap_bytes),
            }
    }

    /// Returns a test-only clone with printable-ASCII base-advance and pair-delta overrides
    /// (dropping contextual rules, which are not `Clone`).
    #[cfg(test)]
    pub(crate) fn clone_with_overrides(
        &self,
        base_overrides: &[(u8, i32)],
        pair_overrides: &[(u8, u8, i32)],
    ) -> Self {
        let mut base_x_advance = self.base_x_advance;
        for &(b, adv) in base_overrides {
            if matches!(b, ASCII_START..=ASCII_END) {
                base_x_advance[usize::from(b - ASCII_START)] = adv;
            }
        }
        let mut deltas = vec![0_i32; ASCII_COUNT * ASCII_COUNT];
        for s1 in 0..ASCII_COUNT {
            let (rights, row_deltas) = self.kern_row(s1);
            for (&b2, &d) in rights.iter().zip(row_deltas) {
                if matches!(b2, ASCII_START..=ASCII_END) {
                    deltas[s1 * ASCII_COUNT + usize::from(b2 - ASCII_START)] = d;
                }
            }
        }
        for &(b1, b2, d) in pair_overrides {
            if matches!(b1, ASCII_START..=ASCII_END) && matches!(b2, ASCII_START..=ASCII_END) {
                deltas[usize::from(b1 - ASCII_START) * ASCII_COUNT + usize::from(b2 - ASCII_START)] = d;
            }
        }
        let (mut kern_first_mask, mut kern_second_mask) = (0_u128, 0_u128);
        let mut kern_offsets = [0_u16; ASCII_COUNT + 1];
        let mut kern_right = Vec::new();
        let mut kern_delta = Vec::new();
        for s1 in 0..ASCII_COUNT {
            kern_offsets[s1] = u16::try_from(kern_right.len()).expect("kern_right fits u16");
            let b1 = slot_to_byte(s1);
            for s2 in 0..ASCII_COUNT {
                let d = deltas[s1 * ASCII_COUNT + s2];
                if d != 0 {
                    let b2 = slot_to_byte(s2);
                    kern_first_mask |= 1_u128 << b1;
                    kern_second_mask |= 1_u128 << b2;
                    kern_right.push(b2);
                    kern_delta.push(d);
                }
            }
        }
        kern_offsets[ASCII_COUNT] = u16::try_from(kern_right.len()).expect("kern_right fits u16");
        Self {
            id: next_table_id(),
            eligible_mask: self.eligible_mask,
            outer_ctx_eligible_mask: self.outer_ctx_eligible_mask,
            non_ascii_context_unsafe_mask: self.non_ascii_context_unsafe_mask,
            edge_context_unsafe_mask: self.edge_context_unsafe_mask,
            fallback_first_mask: self.pair_first_mask,
            fallback_second_mask: self.pair_second_mask,
            pair_first_mask: self.pair_first_mask,
            pair_second_mask: self.pair_second_mask,
            fallback_next_mask: self.fallback_next_mask,
            context_rules: None,
            closed_anchor_unsafe_mask: u128::MAX,
            closed_neighbor_unsafe_mask: u128::MAX,
            kern_first_mask,
            kern_second_mask,
            glyph_id: self.glyph_id,
            notdef_mask: self.notdef_mask,
            base_x_advance,
            advance_bounds: OnceLock::from(None),
            bounds_seed: Mutex::new(None),
            kern_dense: build_kern_dense(&kern_offsets, &kern_right, &kern_delta),
            kern_offsets,
            kern_right: kern_right.into_boxed_slice(),
            kern_delta: kern_delta.into_boxed_slice(),
            punct: OnceLock::new(),
            normalized_coords: self.normalized_coords.clone(),
            segment_guard: self.segment_guard,
            segment_pad: self.segment_pad,
        }
    }

    /// Attaches synthetic static `max_x_advance` bounds to a test-only table (leaving all other
    /// `AdvanceBounds` fields at conservative defaults).
    #[cfg(test)]
    pub(crate) fn with_test_max_x_advance(mut self, max: [i32; ASCII_COUNT]) -> Self {
        self.advance_bounds = OnceLock::from(Some(Box::new(AdvanceBounds {
            single_min: [0; ASCII_COUNT],
            single_max: max,
            lig2_min: [0; ASCII_COUNT],
            lig2_max: max,
            min: [0; ASCII_COUNT],
            max,
            gsub_mutable_mask: 0,
            ligature_mask: 0,
            exact_masks: std::sync::OnceLock::new(),
            has_pair_value2: false,
        })));
        self.bounds_seed = Mutex::new(None);
        self
    }

    #[cfg(test)]
    pub(crate) fn with_test_notdef_byte(mut self, byte: u8) -> Self {
        if matches!(byte, ASCII_START..=ASCII_END) {
            self.glyph_id[usize::from(byte - ASCII_START)] = 0;
            if has_byte(self.eligible_mask, byte) {
                self.notdef_mask |= 1_u128 << byte;
            }
        }
        self
    }

    /// Probes all 97 ASCII slots through `rune-font` and audits OpenType tables fail-closed,
    /// eagerly auditing the optional UI-punctuation extension table as well.
    pub fn build(
        font_data: &[u8],
        font_index: u32,
        harf_shaper: &Shaper<'_>,
        shaper_plan: &ShapePlan,
        language: Option<&Language>,
        features: &[Feature],
        mut buffer: UnicodeBuffer,
    ) -> (Option<Box<Self>>, UnicodeBuffer) {
        let input = BuildInput { font_data, font_index, harf_shaper, shaper_plan, language, features };
        (build_inner(input, true, None, &mut buffer).map(|(t, _)| t), buffer)
    }

    /// Probes all 97 ASCII slots and audits OpenType tables, deferring the optional UI-punctuation
    /// audit until the first run containing UI punctuation when `include_punct` is `false`.
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    pub(crate) fn build_deferred(
        font_data: &[u8], font_index: u32, harf_shaper: &Shaper<'_>, shaper_plan: &ShapePlan,
        language: Option<&Language>, features: &[Feature], include_punct: bool,
        audit_cache: Option<(u64, &mut FaceAuditCache)>, mut buffer: UnicodeBuffer,
    ) -> (Option<(Box<Self>, Option<Box<PunctSeed>>)>, UnicodeBuffer) {
        let input = BuildInput { font_data, font_index, harf_shaper, shaper_plan, language, features };
        (build_inner(input, include_punct, audit_cache, &mut buffer), buffer)
    }

    /// Populates the deferred UI-punctuation table at most once from `seed`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn ensure_punct(
        &self, font: &FontRef<'_>, font_index: u32, harf_shaper: &Shaper<'_>, shaper_plan: &ShapePlan,
        language: Option<&Language>, features: &[Feature], seed: &PunctSeed,
        audit_cache: Option<(u64, &mut FaceAuditCache)>, buffer: &mut UnicodeBuffer,
    ) {
        if self.punct.get().is_some() {
            return;
        }
        let ctx = cold::PunctBuildCtx { font, font_index, harf_shaper, shaper_plan, language, features };
        cold::ensure_punct_cold(self, &ctx, seed, audit_cache, buffer);
    }
}

/// Matches `rune_font::be::round_f32_to_i32` (ties away from zero, saturating on overflow).
#[inline]
fn round_font_f32_to_i32(x: f32) -> i32 {
    if !x.is_finite() {
        0
    } else if x >= 2_147_483_520.0 {
        i32::MAX
    } else if x <= -2_147_483_648.0 {
        i32::MIN
    } else {
        x.round() as i32
    }
}

#[inline]
fn direct_advance(
    hmtx: &rune_font::Hmtx<'_>,
    hvar: Option<rune_font::Hvar<'_>>,
    coords: &[F2Dot14],
    sg: GlyphId,
) -> i32 {
    let base = i32::from(hmtx.advance(sg).unwrap_or(0));
    let delta = hvar.map_or(0, |h| round_font_f32_to_i32(h.advance_delta(sg, coords)));
    round_font_f32_to_i32(base.saturating_add(delta) as f32)
}

#[inline]
fn gpos_var_mode(gpos_var: audit::GposVar<'_>) -> u8 {
    if !gpos_var.has_nonzero_coords {
        0
    } else if gpos_var.ivs.is_some() {
        1
    } else {
        2
    }
}

struct BuildInput<'a, 's> {
    font_data: &'a [u8],
    font_index: u32,
    harf_shaper: &'a Shaper<'s>,
    shaper_plan: &'a ShapePlan,
    language: Option<&'a Language>,
    features: &'a [Feature],
}

#[cold]
#[inline(never)]
fn build_inner(
    input: BuildInput<'_, '_>,
    include_punct: bool,
    mut audit_cache: Option<(u64, &mut FaceAuditCache)>,
    buffer: &mut UnicodeBuffer,
) -> Option<(Box<AsciiShapeTable>, Option<Box<PunctSeed>>)> {
    let BuildInput { font_data, font_index, harf_shaper, shaper_plan, language, features } = input;
    if features.iter().any(|f| !f.is_global()) {
        return None;
    }
    let font = FontRef::from_index(font_data, font_index).ok()?;
    if [*b"morx", *b"mort", *b"kerx", *b"trak"]
        .into_iter()
        .any(|t| font.table_record(Tag::new(t)).is_some())
    {
        return None;
    }
    let has_legacy_kern = audit::check_legacy_kern(&font)?;
    let gdef = Gdef::from_font(&font).ok()?;
    let mark_cd = gdef.and_then(|g| g.glyph_class_def());
    let item_var_store = gdef.and_then(|g| g.item_var_store());
    let is_mark = |g: GlyphId| mark_cd.is_some_and(|cd| cd.get(g) == 3);

    let coords = harf_shaper.coords();
    let has_nonzero_coords = coords.iter().any(|c| c.to_raw() != 0);
    let hmtx = font.hmtx().ok();
    let hvar = if has_nonzero_coords { font.hvar().ok().flatten() } else { None };
    let metrics_direct = hmtx.is_some() && (!has_nonzero_coords || hvar.is_some());
    let active_tags = audit::active_feature_tags(features);
    let gsub = Gsub::from_font(&font).ok()?;
    let gsub_active = match gsub.as_ref() {
        Some(gr) => audit::resolve_gsub_active(gr, &active_tags, language.is_some())?,
        None => Vec::new(),
    };
    let gpos = Gpos::from_font(&font).ok()?;
    let gpos_resolved = match gpos.as_ref() {
        Some(gr) => Some(audit::resolve_gpos_active(gr, &active_tags, language.is_some())?),
        None => None,
    };
    let gpos_has_alt_rvrn = gpos_resolved.as_ref().is_some_and(|r| r.has_alt_rvrn);
    let can_cache_probe = metrics_direct
        && !gpos_has_alt_rvrn
        && (gdef.is_some() || gpos.is_some())
        && shaper_plan.matches_single_glyph_plan(tags::LATN, Direction::LeftToRight, features);

    let probe_env = cold::ProbeEnv {
        font, font_index, harf_shaper, shaper_plan, language, features, coords, hmtx, hvar,
        gsub: gsub.as_ref(), gpos: gpos.as_ref(), can_cache_probe, is_mark: &is_mark,
    };
    let mut probed = cold::probe_ascii_slots(
        &probe_env, audit_cache.as_mut().map(|(id, c)| (*id, &mut **c)), buffer,
    )?;
    let mut st = audit::AuditState::new();
    st.eligible = probed.eligible;
    if (st.eligible & PRINTABLE_MASK).count_ones() < MIN_ELIGIBLE_PRINTABLE {
        return None;
    }

    let gsub_gidx = if let Some(gsub_ref) = gsub.as_ref() && !gsub_active.is_empty() {
        cold::audit_gsub_stage(
            gsub_ref, gsub_active, &probe_env, &mut probed, &mut st,
            audit_cache.as_mut().map(|(id, c)| (*id, &mut **c)),
        )?
    } else {
        None
    };
    if (st.eligible & PRINTABLE_MASK).count_ones() < MIN_ELIGIBLE_PRINTABLE {
        return None;
    }

    let mut gpos_var = cold::build_gpos_var(&font, item_var_store, coords);
    let gpos_scalars = if gpos.is_some() { cold::compute_ivs_scalars(gpos_var.ivs, coords) } else { None };
    gpos_var.region_scalars = gpos_scalars.as_deref();
    let (has_opt_gpos_kern, has_any_gpos_kern) = match (gpos.as_ref(), gpos_resolved) {
        (Some(gpos_ref), Some(resolved)) => cold::audit_gpos_stage(
            gpos_ref, resolved, gpos_var, font_index, &probed, &mut st,
            audit_cache.as_mut().map(|(id, c)| (*id, &mut **c)),
        )?,
        _ => (false, false),
    };
    if has_legacy_kern && has_any_gpos_kern {
        return None;
    }
    let has_legacy_kern_active =
        active_tags.contains(&tags::KERN) && !has_opt_gpos_kern && has_legacy_kern;
    if has_legacy_kern_active {
        audit::audit_legacy_kern_pairs(&font, &probed.slot_gid, &mut st)?;
    }
    if (st.eligible & PRINTABLE_MASK).count_ones() < MIN_ELIGIBLE_PRINTABLE {
        return None;
    }
    let punct = OnceLock::new();
    if include_punct {
        let ascii_view = punct::AsciiAuditView {
            gsub_active: &st.gsub_active, gpos_active: &st.gpos_active, has_legacy_kern_active,
            gpos_has_alt_rvrn, has_gdef: gdef.is_some(), eligible: st.eligible,
            slot_gid: &probed.slot_gid, base_x_advance: &probed.base_x_advance,
            reachable: punct::AsciiReach::Slices(&probed.reachable),
        };
        let built = punct::build(
            &font, font_index, harf_shaper, shaper_plan, language, features, gsub.as_ref(),
            gpos.as_ref(), gpos_var, &ascii_view, &is_mark, audit_cache, buffer,
        );
        drop(punct.set(built));
    }

    let (mut pair_first_mask, mut pair_second_mask) = (0_u128, 0_u128);
    for s1 in 0..ASCII_COUNT {
        let b1 = slot_to_byte(s1);
        if !has_byte(st.eligible, b1) { st.fallback_next_mask[s1] = 0; continue; }
        let m = st.fallback_next_mask[s1] & st.eligible;
        st.fallback_next_mask[s1] = m;
        if m != 0 { pair_first_mask |= 1_u128 << b1; pair_second_mask |= m; }
    }
    let outer_ctx_eligible_mask =
        context::outer_ctx_eligible_mask(st.eligible, gpos.as_ref(), &st.gpos_active, &probed.reachable);
    let (segment_guard, segment_pad) = if st.any_skip_non_marks || st.nested_unsafe {
        (0_u8, 0_u8)
    } else {
        let guard = st.max_back.saturating_add(st.max_look).max(1);
        let pad = guard.saturating_add(st.max_input_tail.saturating_sub(1)).saturating_add(1);
        if pad <= MAX_SEGMENT_PAD { (guard, pad) } else { (0_u8, 0_u8) }
    };
    let (raw_anchor_unsafe, raw_neighbor_unsafe) = if segment_pad == 0 {
        (u128::MAX, u128::MAX)
    } else {
        segment::closed_span_unsafe_masks(gsub.as_ref(), gpos.as_ref(), &segment::ClosedSpanInput {
            gsub_active: &st.gsub_active, gpos_active: &st.gpos_active, reachable: &probed.reachable,
            gidx: gsub_gidx.as_ref(), eligible: st.eligible, raw_rule_count: st.context_rules.len(), raw_ignore_count: st.ignore_rules.len(),
        })
    };
    let can_bound = !has_nonzero_coords
        && language.is_none()
        && !(has_legacy_kern && active_tags.contains(&tags::KERN))
        && !st.any_skip_non_marks
        && !st.nested_unsafe;
    let (advance_bounds, bounds_seed) = if can_bound {
        let seed = BoundsSeed {
            cmap_gids: probed.cmap_gids,
            gsub_active: if include_punct { std::mem::take(&mut st.gsub_active).into_boxed_slice() } else { st.gsub_active.as_slice().into() },
            gsub_nested: std::mem::take(&mut st.gsub_nested).into_boxed_slice(),
            gpos_active: if include_punct { std::mem::take(&mut st.gpos_active).into_boxed_slice() } else { st.gpos_active.as_slice().into() },
        };
        (OnceLock::new(), Mutex::new(Some(Box::new(seed))))
    } else {
        (OnceLock::from(None), Mutex::new(None))
    };
    let punct_seed = (!include_punct).then(|| {
        Box::new(PunctSeed::from_parts(
            std::mem::take(&mut st.gsub_active), std::mem::take(&mut st.gpos_active),
            has_legacy_kern_active, gpos_has_alt_rvrn, probed.slot_gid, &probed.reachable,
        ))
    });
    let context_rules = ContextRuleSet::from_audited(st.context_rules, st.ignore_rules, st.eligible);
    let (ctx_anchor_mask, ctx_adj_union_mask) = context_rules
        .as_deref()
        .map_or((0, 0), |ctx| (ctx.anchor_mask, ctx.adj_union_mask));
    let fallback_first_mask = pair_first_mask | ctx_anchor_mask;
    let fallback_second_mask = pair_second_mask | ctx_adj_union_mask;
    let closed_anchor_unsafe_mask =
        raw_anchor_unsafe | pair_first_mask | pair_second_mask | st.ignore_anchor_unsafe;
    let closed_neighbor_unsafe_mask = raw_neighbor_unsafe
        | pair_first_mask | pair_second_mask | ctx_anchor_mask | st.ignore_neighbor_unsafe;
    let (kern_first_mask, kern_second_mask, kern_offsets, kern_right, kern_delta) =
        build_kern_csr(st.pair_advances, st.pair_dirty_rows, st.eligible, &probed.base_x_advance)?;
    let mut notdef_mask = 0_u128;
    for s in 0..ASCII_COUNT {
        let b = slot_to_byte(s);
        if has_byte(st.eligible, b) && probed.glyph_id[s] == 0 { notdef_mask |= 1_u128 << b; }
    }
    Some((Box::new(AsciiShapeTable {
        id: next_table_id(),
        eligible_mask: st.eligible,
        outer_ctx_eligible_mask,
        non_ascii_context_unsafe_mask: st.ctx_unsafe & st.eligible,
        edge_context_unsafe_mask: st.edge_unsafe & st.eligible,
        fallback_first_mask,
        fallback_second_mask,
        pair_first_mask,
        pair_second_mask,
        fallback_next_mask: st.fallback_next_mask,
        context_rules,
        closed_anchor_unsafe_mask,
        closed_neighbor_unsafe_mask,
        kern_first_mask,
        kern_second_mask,
        glyph_id: probed.glyph_id,
        notdef_mask,
        base_x_advance: probed.base_x_advance,
        advance_bounds,
        bounds_seed,
        kern_dense: build_kern_dense(&kern_offsets, &kern_right, &kern_delta),
        kern_offsets,
        kern_right,
        kern_delta,
        punct,
        normalized_coords: coords.to_vec().into_boxed_slice(),
        segment_guard,
        segment_pad,
    }), punct_seed))
}

#[cold]
#[inline(never)]
fn init_advance_bounds(table: &AsciiShapeTable, font: &FontRef<'_>) -> Option<Box<AdvanceBounds>> {
    let (cmap_gids, gsub_active, gsub_nested, gpos_active) = {
        let guard = table.bounds_seed.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let seed = guard.as_deref()?;
        (seed.cmap_gids, seed.gsub_active.to_vec(), seed.gsub_nested.to_vec(), seed.gpos_active.to_vec())
    };
    let gdef = Gdef::from_font(font).ok()?;
    let mark_cd = gdef.and_then(|g| g.glyph_class_def());
    let is_mark = |g: GlyphId| mark_cd.is_some_and(|cd| cd.get(g) == 3);
    let gsub = Gsub::from_font(font).ok()?;
    let gpos = Gpos::from_font(font).ok()?;
    let slot_gids = table.glyph_id.map(GlyphId::new);
    let mut st = audit::AuditState::new();
    st.gsub_active = gsub_active;
    st.gsub_nested = gsub_nested;
    st.gpos_active = gpos_active;
    bounds::compute_advance_bounds(
        &bounds::BoundsInput {
            font, gsub: gsub.as_ref(), gpos: gpos.as_ref(), cmap_gids: &cmap_gids,
            slot_gids: &slot_gids, base_x_advance: &table.base_x_advance,
            eligible: table.eligible_mask, has_nonzero_coords: false, has_language: false,
            has_legacy_kern_active: false, state: &st,
        },
        &is_mark,
    )
    .map(Box::new)
}

type KernCsr = (u128, u128, [u16; ASCII_COUNT + 1], Box<[u8]>, Box<[i32]>);

#[cold]
#[inline(never)]
fn build_kern_csr(
    pair_advances: Option<Vec<f32>>,
    dirty_rows: u128,
    eligible: u128,
    base_x_advance: &[i32; ASCII_COUNT],
) -> Option<KernCsr> {
    let (mut kern_first_mask, mut kern_second_mask) = (0_u128, 0_u128);
    let mut kern_offsets = [0_u16; ASCII_COUNT + 1];
    let (mut kern_right, mut kern_delta) = (Vec::new(), Vec::new());
    if let Some(advances) = pair_advances {
        // Hoist the 95 eligibility bit tests out of the 95x95 loop to avoid inner-loop u128 shifts.
        let eligible_slots: [bool; ASCII_COUNT] =
            std::array::from_fn(|s| has_byte(eligible, ASCII_START + s as u8));
        for s1 in 0..ASCII_COUNT {
            let row_start = kern_right.len();
            kern_offsets[s1] = u16::try_from(row_start).ok()?;
            if !eligible_slots[s1] { continue; }
            let b1 = ASCII_START + s1 as u8;
            let base = base_x_advance[s1];
            let base_f32 = base as f32;
            let base_exact = round_f32_to_i32(base_f32) == base;
            if base_exact && !has_byte(dirty_rows, b1) { continue; }
            let row = &advances[s1 * ASCII_COUNT..][..ASCII_COUNT];
            for (s2, &adv) in row.iter().enumerate() {
                if (base_exact && adv == base_f32) || !eligible_slots[s2] { continue; }
                let d = round_f32_to_i32(adv).checked_sub(base)?;
                if d != 0 {
                    let b2 = ASCII_START + s2 as u8;
                    kern_second_mask |= ASCII_BIT_LUT[usize::from(b2)];
                    kern_right.push(b2);
                    kern_delta.push(d);
                }
            }
            if kern_right.len() != row_start {
                kern_first_mask |= ASCII_BIT_LUT[usize::from(b1)];
            }
        }
        kern_offsets[ASCII_COUNT] = u16::try_from(kern_right.len()).ok()?;
    }
    Some((kern_first_mask, kern_second_mask, kern_offsets, kern_right.into_boxed_slice(), kern_delta.into_boxed_slice()))
}

#[cold]
#[inline(never)]
fn build_kern_dense(
    kern_offsets: &[u16; ASCII_COUNT + 1],
    kern_right: &[u8],
    kern_delta: &[i32],
) -> Option<Box<[i16; ASCII_COUNT * ASCII_COUNT]>> {
    if kern_right.is_empty() || kern_delta.iter().any(|&d| i16::try_from(d).is_err()) {
        return None;
    }
    let mut dense = vec![0_i16; ASCII_COUNT * ASCII_COUNT];
    for s1 in 0..ASCII_COUNT {
        let (lo, hi, row) = (usize::from(kern_offsets[s1]), usize::from(kern_offsets[s1 + 1]), s1 * ASCII_COUNT);
        for (&b2, &d) in kern_right[lo..hi].iter().zip(&kern_delta[lo..hi]) {
            let s2 = b2.wrapping_sub(ASCII_START) as usize;
            if s2 >= ASCII_COUNT { return None; }
            dense[row + s2] = d as i16;
        }
    }
    dense.into_boxed_slice().try_into().ok()
}

/// Minimum element count before reusable ASCII text buffers reserve extra edit headroom.
pub(in crate::engine) const ASCII_EDIT_HEADROOM_MIN_LEN: usize = 4_096;

/// Exact initial edit headroom reserved on cold large ASCII buffers (`> 4,096` elements).
pub(in crate::engine) const ASCII_INITIAL_EDIT_HEADROOM: usize = 256;

/// Upper bound on proportional (`12.5%`) burst-growth headroom for sustained large-buffer edits.
const ASCII_MAX_BURST_HEADROOM: usize = 16_384;

/// Computes bounded optional edit headroom for `needed > ASCII_EDIT_HEADROOM_MIN_LEN`, clamped so
/// `needed + extra` never exceeds Rust's `isize::MAX`-byte allocation cap when `needed` itself fits.
#[inline]
pub(in crate::engine) fn ascii_edit_headroom_extra(cap: usize, needed: usize, elem_size: usize) -> usize {
    let extra = if cap <= ASCII_EDIT_HEADROOM_MIN_LEN
        || needed > cap.saturating_add(cap / 8).saturating_add(ASCII_INITIAL_EDIT_HEADROOM)
    {
        ASCII_INITIAL_EDIT_HEADROOM
    } else {
        (needed / 8).clamp(ASCII_INITIAL_EDIT_HEADROOM, ASCII_MAX_BURST_HEADROOM)
    };
    let max_elems = (isize::MAX as usize) / elem_size.max(1);
    extra.min(max_elems.saturating_sub(needed))
}

/// Reserves capacity in reusable large-ASCII buffers with bounded edit headroom so interactive
/// single-byte edits avoid `Vec::reserve`'s `2x` doubling cliff while short text pays `0 B` extra.
#[inline]
pub(in crate::engine) fn reserve_ascii_edit_headroom<T>(vec: &mut Vec<T>, additional: usize) {
    let Some(needed) = vec.len().checked_add(additional) else {
        vec.reserve(additional);
        return;
    };
    if needed <= vec.capacity() {
        return;
    }
    if needed <= ASCII_EDIT_HEADROOM_MIN_LEN {
        vec.reserve(additional);
        return;
    }
    let extra = ascii_edit_headroom_extra(vec.capacity(), needed, core::mem::size_of::<T>());
    vec.reserve_exact(needed.saturating_add(extra).saturating_sub(vec.len()));
}
