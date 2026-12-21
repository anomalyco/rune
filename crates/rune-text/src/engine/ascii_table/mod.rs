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
mod punct_tests;
#[cfg(test)]
mod tests;

use std::num::NonZeroU64;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicU64, Ordering};

use rune_font::audit::{Gdef, Gpos, Gsub};
use rune_font::{
    BufferClusterLevel, Direction, F2Dot14, Feature, FontRef, GlyphId, Language, ShapeOptions,
    ShapePlan, Shaper, Tag, UnicodeBuffer, tags,
};

pub(crate) use bounds::{AdvanceBounds, UNBOUNDED_ADVANCE};
pub(crate) use bounds_exact::ExactMasks;
pub(crate) use context::ContextRuleSet;
pub(crate) use face_cache::FaceAuditCache;
use index::{GlyphIndex, SlotReach};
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
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |cur| cur.checked_add(1))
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
            .get_or_init(|| {
                let (cmap_gids, gsub_active, gsub_nested, gpos_active) = {
                    let guard = self.bounds_seed.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    let seed = guard.as_deref()?;
                    (seed.cmap_gids, seed.gsub_active.to_vec(), seed.gsub_nested.to_vec(), seed.gpos_active.to_vec())
                };
                let gdef = Gdef::from_font(font).ok()?;
                let mark_cd = gdef.and_then(|g| g.glyph_class_def());
                let is_mark = |g: GlyphId| mark_cd.is_some_and(|cd| cd.get(g) == 3);
                let gsub = Gsub::from_font(font).ok()?;
                let gpos = Gpos::from_font(font).ok()?;
                let slot_gids = self.glyph_id.map(GlyphId::new);
                let mut st = audit::AuditState::new();
                st.gsub_active = gsub_active;
                st.gsub_nested = gsub_nested;
                st.gpos_active = gpos_active;
                bounds::compute_advance_bounds(
                    &bounds::BoundsInput {
                        font,
                        gsub: gsub.as_ref(),
                        gpos: gpos.as_ref(),
                        cmap_gids: &cmap_gids,
                        slot_gids: &slot_gids,
                        base_x_advance: &self.base_x_advance,
                        eligible: self.eligible_mask,
                        has_nonzero_coords: false,
                        has_language: false,
                        has_legacy_kern_active: false,
                        state: &st,
                    },
                    &is_mark,
                )
                .map(Box::new)
            })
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
        let built = build_inner(
            font_data,
            font_index,
            harf_shaper,
            shaper_plan,
            language,
            features,
            true,
            None,
            &mut buffer,
        )
        .map(|(t, _)| t);
        (built, buffer)
    }

    /// Probes all 97 ASCII slots and audits OpenType tables, deferring the optional UI-punctuation
    /// audit until the first run containing UI punctuation when `include_punct` is `false`.
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    pub(crate) fn build_deferred(
        font_data: &[u8],
        font_index: u32,
        harf_shaper: &Shaper<'_>,
        shaper_plan: &ShapePlan,
        language: Option<&Language>,
        features: &[Feature],
        include_punct: bool,
        audit_cache: Option<(u64, &mut FaceAuditCache)>,
        mut buffer: UnicodeBuffer,
    ) -> (Option<(Box<Self>, Option<Box<PunctSeed>>)>, UnicodeBuffer) {
        let built = build_inner(
            font_data,
            font_index,
            harf_shaper,
            shaper_plan,
            language,
            features,
            include_punct,
            audit_cache,
            &mut buffer,
        );
        (built, buffer)
    }

    /// Populates the deferred UI-punctuation table at most once from `seed`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn ensure_punct(
        &self,
        font: &FontRef<'_>,
        font_index: u32,
        harf_shaper: &Shaper<'_>,
        shaper_plan: &ShapePlan,
        language: Option<&Language>,
        features: &[Feature],
        seed: &PunctSeed,
        audit_cache: Option<(u64, &mut FaceAuditCache)>,
        buffer: &mut UnicodeBuffer,
    ) {
        if self.punct.get().is_some() {
            return;
        }
        let built = (|| {
            let gdef = Gdef::from_font(font).ok()?;
            let mark_cd = gdef.and_then(|g| g.glyph_class_def());
            let item_var_store = gdef.and_then(|g| g.item_var_store());
            let is_mark = |g: GlyphId| mark_cd.is_some_and(|cd| cd.get(g) == 3);
            let gsub = Gsub::from_font(font).ok()?;
            let gpos = Gpos::from_font(font).ok()?;
            let gpos_var = build_gpos_var(font, item_var_store, harf_shaper.coords());
            let ascii_view = punct::AsciiAuditView {
                gsub_active: &seed.gsub_active,
                gpos_active: &seed.gpos_active,
                has_legacy_kern_active: seed.has_legacy_kern_active,
                gpos_has_alt_rvrn: seed.gpos_has_alt_rvrn,
                has_gdef: gdef.is_some(),
                eligible: self.eligible_mask,
                slot_gid: &seed.slot_gid,
                base_x_advance: &self.base_x_advance,
                reachable: seed.as_reach(),
            };
            punct::build(
                font, font_index, harf_shaper, shaper_plan, language, features, gsub.as_ref(),
                gpos.as_ref(), gpos_var, &ascii_view, &is_mark, audit_cache, buffer,
            )
        })();
        drop(self.punct.set(built));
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

fn build_gpos_var<'a>(
    font: &FontRef<'a>,
    item_var_store: Option<rune_font::ItemVariationStore<'a>>,
    coords: &'a [F2Dot14],
) -> audit::GposVar<'a> {
    let has_nonzero_coords = coords.iter().any(|c| c.to_raw() != 0);
    // Without a valid `HVAR`, `rune-font` writes unrounded `gvar` phantom-point `f32` advances
    // (matching `TableView::has_gvar_outlines`), which the singleton probe rounds.
    let unrounded_gvar_adv = has_nonzero_coords
        && font.table_record(tags::GVAR).is_some()
        && font.table_record(tags::GLYF).is_some()
        && font.table_record(tags::LOCA).is_some()
        && !font.hvar().is_ok_and(|t| t.is_some());
    audit::GposVar {
        has_nonzero_coords,
        ivs: item_var_store.filter(|_| has_nonzero_coords && !unrounded_gvar_adv),
        coords,
    }
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn build_inner(
    font_data: &[u8],
    font_index: u32,
    harf_shaper: &Shaper<'_>,
    shaper_plan: &ShapePlan,
    language: Option<&Language>,
    features: &[Feature],
    include_punct: bool,
    mut audit_cache: Option<(u64, &mut FaceAuditCache)>,
    buffer: &mut UnicodeBuffer,
) -> Option<(Box<AsciiShapeTable>, Option<Box<PunctSeed>>)> {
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
    let mut probe_key: Option<(Vec<u64>, usize, bool)> = None;
    let cached_probe = if can_cache_probe && let Some((blob_id, cache)) = audit_cache.as_mut() {
        let mut scratch = std::mem::take(&mut cache.probe_scratch);
        let prev_cap = scratch.capacity();
        let Some(has_single_gpos) = audit::collect_plan_probe_key(shaper_plan, gsub.as_ref(), gpos.as_ref(), &mut scratch) else {
            cache.restore_probe_scratch(scratch, prev_cap);
            return None;
        };
        let hit = cache.get_probe(*blob_id, font_index, &scratch);
        if hit.is_some() {
            cache.restore_probe_scratch(scratch, prev_cap);
        } else {
            probe_key = Some((scratch, prev_cap, has_single_gpos));
        }
        hit
    } else {
        None
    };

    let mut glyph_id = [0_u16; ASCII_COUNT];
    let mut base_x_advance = [0_i32; ASCII_COUNT];
    let mut cmap_gids = [GlyphId::NOTDEF; ASCII_COUNT];
    let mut slot_gid = [GlyphId::NOTDEF; TOTAL_SLOTS];
    let mut reachable: Vec<SlotReach> = vec![SlotReach::new(); TOTAL_SLOTS];
    let mut st = audit::AuditState::new();
    let mut probe_mismatch_mask = 0_u128;

    let probe_one = |byte: u8, cmap_gid: GlyphId, buffer: &mut UnicodeBuffer| -> Option<(GlyphId, i32)> {
        let mut probe = std::mem::take(buffer);
        probe.clear();
        probe.set_cluster_level(BufferClusterLevel::MonotoneCharacters);
        probe.add(char::from(byte), 0);
        probe.set_direction(Direction::LeftToRight);
        probe.set_script(tags::LATN);
        if let Some(&lang) = language {
            probe.set_language(lang);
        }
        let gbuf = harf_shaper.shape(probe, ShapeOptions::new().plan(Some(shaper_plan)).features(features));
        let (infos, positions) = (gbuf.glyph_infos(), gbuf.glyph_positions());
        let out = if infos.len() == 1
            && positions.len() == 1
            && let Ok(gid16) = u16::try_from(infos[0].glyph_id)
        {
            let (sg, pos) = (GlyphId::new(gid16), positions[0]);
            (pos.x_offset == 0 && pos.y_offset == 0 && pos.y_advance == 0 && !is_mark(cmap_gid) && !is_mark(sg))
                .then_some((sg, pos.x_advance))
        } else {
            None
        };
        *buffer = gbuf.clear();
        out
    };
    let direct_adv = |hmtx_ref: &rune_font::Hmtx<'_>, sg: GlyphId| -> i32 {
        direct_advance(hmtx_ref, hvar, coords, sg)
    };

    if let (Some(snap), Some(hmtx_ref)) = (cached_probe, hmtx.as_ref()) {
        cmap_gids = snap.cmap_gids;
        slot_gid = snap.slot_gid;
        glyph_id = snap.glyph_id;
        st.eligible = snap.init_eligible & !snap.reprobe_mask;
        let charmap = (snap.reprobe_mask != 0).then(|| font.cmap().ok()).flatten();
        for slot in 0..TOTAL_SLOTS {
            let byte = slot_to_byte(slot);
            if has_byte(snap.reprobe_mask, byte) {
                let cg = if slot < ASCII_COUNT {
                    cmap_gids[slot]
                } else {
                    charmap.as_ref().and_then(|c| c.map(char::from(byte))).unwrap_or(GlyphId::NOTDEF)
                };
                slot_gid[slot] = cg;
                reachable[slot].push(cg);
                if let Some((sg, adv)) = probe_one(byte, cg, buffer) {
                    st.eligible |= 1_u128 << byte;
                    slot_gid[slot] = sg;
                    if slot < ASCII_COUNT {
                        glyph_id[slot] = sg.0;
                        base_x_advance[slot] = adv;
                    }
                    if sg != cg {
                        reachable[slot].push(sg);
                    }
                } else if slot < ASCII_COUNT {
                    glyph_id[slot] = 0;
                    base_x_advance[slot] = 0;
                }
            } else {
                let sg = slot_gid[slot];
                if slot < ASCII_COUNT {
                    let cg = cmap_gids[slot];
                    reachable[slot].push(cg);
                    if has_byte(st.eligible, byte) {
                        if sg != cg {
                            reachable[slot].push(sg);
                        }
                        base_x_advance[slot] = direct_adv(hmtx_ref, sg);
                    }
                } else {
                    reachable[slot].push(sg);
                }
            }
        }
    } else {
        let charmap = font.cmap().ok();
        if let Some(cm) = charmap.as_ref() {
            for (slot, dst) in cmap_gids.iter_mut().enumerate() {
                *dst = cm.map(char::from(slot_to_byte(slot))).unwrap_or(GlyphId::NOTDEF);
            }
        }
        let must_probe = if can_cache_probe
            && charmap.is_some()
            && harf_shaper.data().units_per_em() != 0
        {
            audit::single_glyph_probe_mask(
                shaper_plan, gsub.as_ref(), gpos.as_ref(), &cmap_gids, slot_to_byte, PRINTABLE_MASK,
            )
            .unwrap_or(ALL_AUDITED_MASK)
                | !PRINTABLE_MASK
        } else {
            ALL_AUDITED_MASK
        };
        for slot in 0..TOTAL_SLOTS {
            let byte = slot_to_byte(slot);
            let cmap_gid = if slot < ASCII_COUNT {
                cmap_gids[slot]
            } else {
                charmap
                    .as_ref()
                    .and_then(|c| c.map(char::from(byte)))
                    .unwrap_or(GlyphId::NOTDEF)
            };
            slot_gid[slot] = cmap_gid;
            reachable[slot].push(cmap_gid);
            let probed = if slot < ASCII_COUNT
                && cmap_gid != GlyphId::NOTDEF
                && !is_mark(cmap_gid)
                && !has_byte(must_probe, byte)
                && let Some(hmtx_ref) = hmtx.as_ref()
            {
                Some((cmap_gid, direct_adv(hmtx_ref, cmap_gid)))
            } else {
                probe_one(byte, cmap_gid, buffer)
            };
            if let Some((sg, adv)) = probed {
                st.eligible |= 1_u128 << byte;
                slot_gid[slot] = sg;
                if slot < ASCII_COUNT {
                    glyph_id[slot] = sg.0;
                    base_x_advance[slot] = adv;
                    if can_cache_probe && let Some(hmtx_ref) = hmtx.as_ref() && direct_adv(hmtx_ref, sg) != adv {
                        probe_mismatch_mask |= 1_u128 << byte;
                    }
                } else if sg != cmap_gid {
                    probe_mismatch_mask |= 1_u128 << byte;
                }
                if sg != cmap_gid {
                    reachable[slot].push(sg);
                }
            }
        }
    }
    let probe_init_eligible = st.eligible;
    if let (Some((scratch, prev_cap, has_single_gpos)), Some((blob_id, cache))) = (probe_key.take(), audit_cache.as_mut()) {
        if (probe_init_eligible & PRINTABLE_MASK).count_ones() >= MIN_ELIGIBLE_PRINTABLE {
            let gpos_mask = if has_single_gpos && let Some(gr) = gpos.as_ref() {
                let mut plan_gpos: Vec<u16> = shaper_plan.gpos_plan_entries().map(|e| e.0).collect();
                rune_core::sort::small_sort_unstable_by(&mut plan_gpos, |a, b| a < b);
                plan_gpos.dedup();
                audit::probe_gpos_reprobe_mask(gr, &plan_gpos, &slot_gid, slot_to_byte, ALL_AUDITED_MASK)
                    .unwrap_or(ALL_AUDITED_MASK)
            } else {
                0
            };
            // Also re-probe initially ineligible slots so a GSUB-substituted glyph rejected for a
            // variable nonzero GPOS offset at one weight is not permanently hidden at another weight.
            let ineligible_mask = ALL_AUDITED_MASK & !probe_init_eligible;
            cache.insert_probe(
                *blob_id,
                font_index,
                &scratch,
                face_cache::ProbeSnapshot {
                    init_eligible: probe_init_eligible,
                    reprobe_mask: probe_mismatch_mask | gpos_mask | ineligible_mask,
                    cmap_gids,
                    slot_gid,
                    glyph_id,
                },
            );
        }
        cache.restore_probe_scratch(scratch, prev_cap);
    }
    if (st.eligible & PRINTABLE_MASK).count_ones() < MIN_ELIGIBLE_PRINTABLE {
        return None;
    }

    let mut gsub_gidx: Option<GlyphIndex> = None;
    if let Some(gsub_ref) = gsub.as_ref() {
        let active = gsub_active;
        if !active.is_empty() {
            let init_eligible = st.eligible;
            let hit = match audit_cache.as_mut() {
                Some((blob_id, cache)) => cache.apply_gsub(
                    *blob_id, font_index, init_eligible, &slot_gid, &active, &mut st, &mut reachable,
                ),
                None => None,
            };
            match hit {
                Some(true) => {}
                Some(false) => return None,
                None => {
                    let active_key = active.clone();
                    let res = audit::audit_gsub_lookups(gsub_ref, active, &is_mark, &mut reachable, &mut st);
                    if let Some((blob_id, cache)) = audit_cache.as_mut() {
                        cache.insert_gsub(
                            *blob_id,
                            font_index,
                            init_eligible,
                            slot_gid,
                            &active_key,
                            res.as_ref().map(|_| (&st, reachable.as_slice())),
                        );
                    }
                    gsub_gidx = res?;
                }
            }
        }
    }
    if (st.eligible & PRINTABLE_MASK).count_ones() < MIN_ELIGIBLE_PRINTABLE {
        return None;
    }

    let gpos_var = build_gpos_var(&font, item_var_store, coords);
    let (has_opt_gpos_kern, has_any_gpos_kern) = if let (Some(gpos_ref), Some(resolved)) = (gpos.as_ref(), gpos_resolved) {
        if !resolved.active.is_empty() {
            let var_mode = gpos_var_mode(gpos_var);
            let in_eligible = st.eligible;
            let hit = match audit_cache.as_mut() {
                Some((blob_id, cache)) => cache.apply_gpos(
                    *blob_id,
                    font_index,
                    var_mode,
                    in_eligible,
                    &slot_gid,
                    &resolved.active,
                    gpos_var,
                    &base_x_advance,
                    &mut st,
                ),
                None => None,
            };
            match hit {
                Some(true) => {}
                Some(false) => return None,
                None => {
                    if let Some((blob_id, cache)) = audit_cache.as_mut() {
                        let active_key = resolved.active.clone();
                        let mut gpos_st = audit::AuditState::new();
                        gpos_st.eligible = in_eligible;
                        let mut recorder = face_cache::PairRecorder::new();
                        let res = audit::audit_gpos_lookups(
                            gpos_ref,
                            resolved.active,
                            gpos_var,
                            &slot_gid,
                            &base_x_advance,
                            &mut gpos_st,
                            Some(&mut recorder),
                        );
                        match res {
                            Some((eligible_after_loop, var_single_mask)) => {
                                let fits_rules = gpos_st.context_rules.is_empty()
                                    || (gpos_st.context_rules.len() < context::MAX_CONTEXT_RULES
                                        && st.context_rules.len().saturating_add(gpos_st.context_rules.len())
                                            <= context::MAX_CONTEXT_RULES);
                                if recorder.cacheable && gpos_st.context_rules.len() < context::MAX_CONTEXT_RULES {
                                    cache.insert_gpos(
                                        *blob_id,
                                        font_index,
                                        var_mode,
                                        in_eligible,
                                        slot_gid,
                                        &active_key,
                                        Some((&gpos_st, eligible_after_loop, var_single_mask, recorder.steps)),
                                    );
                                }
                                if fits_rules {
                                    st.eligible = gpos_st.eligible;
                                    st.ctx_unsafe |= gpos_st.ctx_unsafe;
                                    st.edge_unsafe |= gpos_st.edge_unsafe;
                                    for (dst, &src) in st.fallback_next_mask.iter_mut().zip(&gpos_st.fallback_next_mask) {
                                        *dst |= src;
                                    }
                                    for rule in gpos_st.context_rules {
                                        let pushed = context::push_or_merge_rule(&mut st.context_rules, rule);
                                        debug_assert!(pushed);
                                    }
                                    st.any_skip_non_marks |= gpos_st.any_skip_non_marks;
                                    st.nested_unsafe |= gpos_st.nested_unsafe;
                                    st.max_back = st.max_back.max(gpos_st.max_back);
                                    st.max_look = st.max_look.max(gpos_st.max_look);
                                    st.max_input_tail = st.max_input_tail.max(gpos_st.max_input_tail);
                                    st.pair_advances = gpos_st.pair_advances;
                                    st.gpos_active = gpos_st.gpos_active;
                                } else {
                                    audit::audit_gpos_lookups(
                                        gpos_ref,
                                        gpos_st.gpos_active,
                                        gpos_var,
                                        &slot_gid,
                                        &base_x_advance,
                                        &mut st,
                                        None,
                                    )?;
                                }
                            }
                            None => {
                                if recorder.cacheable {
                                    cache.insert_gpos(
                                        *blob_id,
                                        font_index,
                                        var_mode,
                                        in_eligible,
                                        slot_gid,
                                        &active_key,
                                        None,
                                    );
                                }
                                return None;
                            }
                        }
                    } else {
                        audit::audit_gpos_lookups(
                            gpos_ref,
                            resolved.active,
                            gpos_var,
                            &slot_gid,
                            &base_x_advance,
                            &mut st,
                            None,
                        )?;
                    }
                }
            }
        }
        (resolved.has_optional_kern, resolved.has_any_kern)
    } else {
        (false, false)
    };
    if has_legacy_kern && has_any_gpos_kern {
        return None;
    }
    let has_legacy_kern_active =
        active_tags.contains(&tags::KERN) && !has_opt_gpos_kern && has_legacy_kern;
    if has_legacy_kern_active {
        audit::audit_legacy_kern_pairs(&font, &slot_gid, &mut st)?;
    }
    if (st.eligible & PRINTABLE_MASK).count_ones() < MIN_ELIGIBLE_PRINTABLE {
        return None;
    }
    let punct = OnceLock::new();
    if include_punct {
        let ascii_view = punct::AsciiAuditView {
            gsub_active: &st.gsub_active,
            gpos_active: &st.gpos_active,
            has_legacy_kern_active,
            gpos_has_alt_rvrn,
            has_gdef: gdef.is_some(),
            eligible: st.eligible,
            slot_gid: &slot_gid,
            base_x_advance: &base_x_advance,
            reachable: punct::AsciiReach::Slices(&reachable),
        };
        let built = punct::build(
            &font, font_index, harf_shaper, shaper_plan, language, features, gsub.as_ref(),
            gpos.as_ref(), gpos_var, &ascii_view, &is_mark, audit_cache, buffer,
        );
        drop(punct.set(built));
    }

    let mut pair_first_mask = 0_u128;
    let mut pair_second_mask = 0_u128;
    for s1 in 0..ASCII_COUNT {
        let b1 = slot_to_byte(s1);
        if !has_byte(st.eligible, b1) {
            st.fallback_next_mask[s1] = 0;
            continue;
        }
        let m = st.fallback_next_mask[s1] & st.eligible;
        st.fallback_next_mask[s1] = m;
        if m != 0 {
            pair_first_mask |= 1_u128 << b1;
            pair_second_mask |= m;
        }
    }
    let outer_ctx_eligible_mask =
        context::outer_ctx_eligible_mask(st.eligible, gpos.as_ref(), &st.gpos_active, &reachable);
    let (segment_guard, segment_pad) = if st.any_skip_non_marks || st.nested_unsafe {
        (0_u8, 0_u8)
    } else {
        let guard = st.max_back.saturating_add(st.max_look).max(1);
        let pad = guard
            .saturating_add(st.max_input_tail.saturating_sub(1))
            .saturating_add(1);
        if pad <= MAX_SEGMENT_PAD { (guard, pad) } else { (0_u8, 0_u8) }
    };
    let (raw_anchor_unsafe, raw_neighbor_unsafe) = if segment_pad == 0 {
        (u128::MAX, u128::MAX)
    } else {
        segment::closed_span_unsafe_masks(gsub.as_ref(), gpos.as_ref(), &segment::ClosedSpanInput {
            gsub_active: &st.gsub_active, gpos_active: &st.gpos_active, reachable: &reachable,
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
            cmap_gids,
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
            std::mem::take(&mut st.gsub_active),
            std::mem::take(&mut st.gpos_active),
            has_legacy_kern_active,
            gpos_has_alt_rvrn,
            slot_gid,
            &reachable,
        ))
    });
    let context_rules =
        ContextRuleSet::from_audited(st.context_rules, st.ignore_rules, st.eligible);
    let (ctx_anchor_mask, ctx_adj_union_mask) = context_rules
        .as_deref()
        .map_or((0, 0), |ctx| (ctx.anchor_mask, ctx.adj_union_mask));
    let fallback_first_mask = pair_first_mask | ctx_anchor_mask;
    let fallback_second_mask = pair_second_mask | ctx_adj_union_mask;
    let closed_anchor_unsafe_mask =
        raw_anchor_unsafe | pair_first_mask | pair_second_mask | st.ignore_anchor_unsafe;
    let closed_neighbor_unsafe_mask = raw_neighbor_unsafe
        | pair_first_mask
        | pair_second_mask
        | ctx_anchor_mask
        | st.ignore_neighbor_unsafe;

    let (mut kern_first_mask, mut kern_second_mask) = (0_u128, 0_u128);
    let mut kern_offsets = [0_u16; ASCII_COUNT + 1];
    let mut kern_right = Vec::new();
    let mut kern_delta = Vec::new();
    if let Some(advances) = st.pair_advances {
        for s1 in 0..ASCII_COUNT {
            kern_offsets[s1] = u16::try_from(kern_right.len()).ok()?;
            let b1 = slot_to_byte(s1);
            if !has_byte(st.eligible, b1) {
                continue;
            }
            let base = base_x_advance[s1];
            for s2 in 0..ASCII_COUNT {
                let b2 = slot_to_byte(s2);
                if !has_byte(st.eligible, b2) {
                    continue;
                }
                let d = round_f32_to_i32(advances[s1 * ASCII_COUNT + s2]).checked_sub(base)?;
                if d != 0 {
                    kern_first_mask |= 1_u128 << b1;
                    kern_second_mask |= 1_u128 << b2;
                    kern_right.push(b2);
                    kern_delta.push(d);
                }
            }
        }
        kern_offsets[ASCII_COUNT] = u16::try_from(kern_right.len()).ok()?;
    }

    let mut notdef_mask = 0_u128;
    for s in 0..ASCII_COUNT {
        let b = slot_to_byte(s);
        if has_byte(st.eligible, b) && glyph_id[s] == 0 {
            notdef_mask |= 1_u128 << b;
        }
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
        glyph_id,
        notdef_mask,
        base_x_advance,
        advance_bounds,
        bounds_seed,
        kern_dense: build_kern_dense(&kern_offsets, &kern_right, &kern_delta),
        kern_offsets,
        kern_right: kern_right.into_boxed_slice(),
        kern_delta: kern_delta.into_boxed_slice(),
        punct,
        normalized_coords: coords.to_vec().into_boxed_slice(),
        segment_guard,
        segment_pad,
    }), punct_seed))
}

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
        let lo = usize::from(kern_offsets[s1]);
        let hi = usize::from(kern_offsets[s1 + 1]);
        let row = s1 * ASCII_COUNT;
        for (&b2, &d) in kern_right[lo..hi].iter().zip(&kern_delta[lo..hi]) {
            let s2 = b2.wrapping_sub(ASCII_START) as usize;
            if s2 >= ASCII_COUNT {
                return None;
            }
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
