// Copyright 2026 the Parley Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! HarfRust-verified per-`ShapePlan` ASCII shaping fast path (Rune: `vendor/parley_engine.patch`).
//!
//! Lazily built once a cached shape plan warms past `ASCII_TABLE_WARMUP_RUNS` plain-ASCII LTR `Latn` runs. Single-glyph
//! mappings and base advances are probed directly through `harfrust`, while `GSUB`, `GPOS`, `GDEF`,
//! and `kern` tables are audited fail-closed so output matches `harfrust` bit-for-bit (0-ULP).

use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;

use skrifa::raw::tables::gpos::{
    self, PairPos, PositionSubtables, Value, ValueContext, ValueFormat,
};
use skrifa::raw::tables::gsub::{self, SingleSubst, SubstitutionSubtables};
use skrifa::raw::tables::kern::SubtableKind;
use skrifa::raw::tables::layout::{
    ChainedSequenceContext, ClassDef, CoverageTable, FeatureList, LangSys, LookupFlag, Script,
    ScriptList, SequenceContext, SequenceLookupRecord,
};
use skrifa::raw::{FontRef, ReadError, TableProvider};
use skrifa::{GlyphId, GlyphId16, MetadataProvider, Tag};

const ASCII_START: u8 = 0x20;
const ASCII_END: u8 = 0x7E;
const ASCII_COUNT: usize = 95;
const SLOT_CR: usize = 95;
const SLOT_LF: usize = 96;
const TOTAL_SLOTS: usize = 97;
const PRINTABLE_MASK: u128 = ((1_u128 << ASCII_COUNT) - 1) << ASCII_START;
const ALL_AUDITED_MASK: u128 = PRINTABLE_MASK | (1_u128 << b'\r') | (1_u128 << b'\n');
/// Number of disjoint contextual/ligature dirty spans stored inline in [`SegmentPlan`].
pub(crate) const INLINE_DIRTY_SPANS: usize = 8;
/// Upper bound on disjoint contextual/ligature dirty spans shaped separately in one run.
pub(crate) const MAX_DIRTY_SPANS: usize = 512;
/// Upper bound on raw disjoint dirty spans collected before coalescing to [`MAX_DIRTY_SPANS`].
const MAX_RAW_DIRTY_SPANS: usize = 8_192;
/// Plain-ASCII bytes required per additional dirty-span slot above [`INLINE_DIRTY_SPANS`].
const BYTES_PER_DIRTY_SPAN_BUDGET: usize = 64;
/// Minimum clean ASCII bytes required for segmented shaping to beat one full `harfrust` call.
const MIN_SEGMENT_CLEAN_BYTES: usize = 16;
/// Maximum boundary padding per dirty-span side; deeper contextual tables stay whole-run only.
const MAX_SEGMENT_PAD: u8 = 24;

/// Non-overlapping padded dirty spans inside a plain-ASCII run that require `harfrust` shaping,
/// leaving all remaining bytes to direct [`AsciiShapeTable`] emission.
pub(crate) struct SegmentPlan {
    inline: [(u32, u32); INLINE_DIRTY_SPANS],
    overflow: Vec<(u32, u32)>,
    len: usize,
    dirty_bytes: usize,
}

impl SegmentPlan {
    #[inline]
    pub(crate) fn dirty_spans(&self) -> &[(u32, u32)] {
        if self.overflow.is_empty() {
            &self.inline[..self.len]
        } else {
            &self.overflow
        }
    }

    #[inline]
    pub(crate) const fn dirty_bytes(&self) -> usize {
        self.dirty_bytes
    }
}

/// Returns whether every byte in `bytes` lies in the audited plain-ASCII set
/// (`0x20..=0x7E` plus `\r`/`\n`).
#[inline]
pub(crate) fn is_plain_ascii_text(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .all(|&b| matches!(b, ASCII_START..=ASCII_END | b'\r' | b'\n'))
}

/// Scans `bytes` in one pass for plain ASCII (`0x20..=0x7E` plus `\r`/`\n`), returning its
/// 128-bit byte-presence mask or `None` if any byte lies outside that set.
#[inline]
pub(crate) fn scan_plain_ascii(bytes: &[u8]) -> Option<u128> {
    let mut all = 0_u128;
    for &b in bytes {
        if matches!(b, ASCII_START..=ASCII_END | b'\r' | b'\n') {
            all |= 1_u128 << b;
        } else {
            return None;
        }
    }
    Some(all)
}

#[inline]
const fn slot_to_byte(slot: usize) -> u8 {
    match slot {
        SLOT_CR => b'\r',
        SLOT_LF => b'\n',
        #[expect(clippy::cast_possible_truncation, reason = "slot < 95 fits in u8")]
        _ => ASCII_START + slot as u8,
    }
}

#[inline]
const fn has_byte(mask: u128, byte: u8) -> bool {
    (mask & (1_u128 << byte)) != 0
}

/// Retains the `MAX_DIRTY_SPANS - 1` largest interior clean gaps in `spans`, merging the
/// remaining spans in place without altering any outer padded boundary.
///
/// Returns the exact post-merge dirty byte count, or `None` if coalescing pushes dirty coverage
/// above `n / 2` or leaves fewer than `MIN_SEGMENT_CLEAN_BYTES` clean bytes.
#[cold]
#[inline(never)]
fn coalesce_dirty_spans(spans: &mut Vec<(u32, u32)>, n: usize) -> Option<usize> {
    const KEEP_GAPS: usize = MAX_DIRTY_SPANS - 1;

    let len = spans.len();
    debug_assert!(
        len > MAX_DIRTY_SPANS,
        "coalesce_dirty_spans only runs above MAX_DIRTY_SPANS"
    );

    #[inline]
    fn sift_down(heap: &mut [u64], mut pos: usize) {
        let heap_len = heap.len();
        loop {
            let left = pos * 2 + 1;
            if left >= heap_len {
                break;
            }
            let right = left + 1;
            let smallest = if right < heap_len && heap[right] < heap[left] {
                right
            } else {
                left
            };
            if heap[pos] <= heap[smallest] {
                break;
            }
            heap.swap(pos, smallest);
            pos = smallest;
        }
    }

    let mut heap = [0_u64; KEEP_GAPS];
    for (i, slot) in heap.iter_mut().enumerate() {
        let gap = spans[i + 1].0 - spans[i].1;
        *slot = (u64::from(gap) << 32) | (i as u64);
    }
    for i in (0..KEEP_GAPS / 2).rev() {
        sift_down(&mut heap, i);
    }

    for i in KEEP_GAPS..(len - 1) {
        let gap = spans[i + 1].0 - spans[i].1;
        let key = (u64::from(gap) << 32) | (i as u64);
        if key > heap[0] {
            heap[0] = key;
            sift_down(&mut heap, 0);
        }
    }

    let mut kept_clean_bytes = 0_usize;
    for &key in &heap {
        kept_clean_bytes += u32::try_from(key >> 32).unwrap_or(0) as usize;
    }
    let merged_dirty = (spans[len - 1].1 - spans[0].0) as usize - kept_clean_bytes;
    if merged_dirty > n / 2 || n.saturating_sub(merged_dirty) < MIN_SEGMENT_CLEAN_BYTES {
        return None;
    }

    for key in &mut heap {
        *key &= u64::from(u32::MAX);
    }
    heap.sort_unstable();

    let mut write_idx = 0_usize;
    let mut cur_start = spans[0].0;
    for key in heap {
        let split_after = u32::try_from(key).unwrap_or(0) as usize;
        spans[write_idx] = (cur_start, spans[split_after].1);
        write_idx += 1;
        cur_start = spans[split_after + 1].0;
    }
    spans[write_idx] = (cur_start, spans[len - 1].1);
    spans.truncate(MAX_DIRTY_SPANS);

    Some(merged_dirty)
}

/// Verified per-`ShapePlan` lookup table for 0-ULP ASCII shaping.
pub(crate) struct AsciiShapeTable {
    eligible_mask: u128,
    non_ascii_context_unsafe_mask: u128,
    edge_context_unsafe_mask: u128,
    fallback_first_mask: u128,
    fallback_second_mask: u128,
    fallback_next_mask: [u128; ASCII_COUNT],
    kern_first_mask: u128,
    kern_second_mask: u128,
    glyph_id: [u16; ASCII_COUNT],
    base_x_advance: [i32; ASCII_COUNT],
    kern_offsets: [u16; ASCII_COUNT + 1],
    kern_right: Box<[u8]>,
    kern_delta: Box<[i32]>,
    normalized_coords: Box<[harfrust::NormalizedCoord]>,
    segment_guard: u8,
    segment_pad: u8,
}

impl AsciiShapeTable {
    /// Returns whether `bytes` (with byte-presence mask `used_mask`) can be shaped bit-for-bit
    /// identically to `harfrust` using this table.
    #[inline]
    pub(crate) fn can_shape(
        &self,
        bytes: &[u8],
        used_mask: u128,
        text_is_plain_ascii: bool,
        whole_text: bool,
    ) -> bool {
        let mut allowed = self.eligible_mask;
        if !text_is_plain_ascii {
            allowed &= !self.non_ascii_context_unsafe_mask;
        }
        if !whole_text {
            allowed &= !self.edge_context_unsafe_mask;
        }
        if (used_mask & !allowed) != 0 {
            return false;
        }
        if (used_mask & self.fallback_first_mask) == 0
            || (used_mask & self.fallback_second_mask) == 0
        {
            return true;
        }
        for pair in bytes.windows(2) {
            let b0 = pair[0];
            if b0 >= ASCII_START
                && has_byte(
                    self.fallback_next_mask[usize::from(b0 - ASCII_START)],
                    pair[1],
                )
            {
                return false;
            }
        }
        true
    }

    /// Plans padded dirty spans for a plain-ASCII run that missed whole-run [`Self::can_shape`]
    /// solely due to contextual/ligature pairs in `fallback_next_mask`.
    ///
    /// Returns `None` if any byte is outside `allowed`, if active lookups disable segmentation
    /// (`segment_pad == 0`), if `bytes.len()` exceeds `u32::MAX`, if raw disjoint dirty spans
    /// exceed `(bytes.len() / BYTES_PER_DIRTY_SPAN_BUDGET).clamp(INLINE_DIRTY_SPANS, MAX_RAW_DIRTY_SPANS)`,
    /// if a multi-span run exceeding `INLINE_DIRTY_SPANS` has more than half its bytes dirty
    /// (including after coalescing runs above `MAX_DIRTY_SPANS` down to `MAX_DIRTY_SPANS`), or
    /// if fewer than `MIN_SEGMENT_CLEAN_BYTES` clean bytes remain after padding.
    pub(crate) fn plan_segments(
        &self,
        bytes: &[u8],
        used_mask: u128,
        text_is_plain_ascii: bool,
        whole_text: bool,
    ) -> Option<SegmentPlan> {
        let n = bytes.len();
        if self.segment_pad == 0
            || n < MIN_SEGMENT_CLEAN_BYTES + 2
            || u32::try_from(n).is_err()
        {
            return None;
        }
        let mut allowed = self.eligible_mask;
        if !text_is_plain_ascii {
            allowed &= !self.non_ascii_context_unsafe_mask;
        }
        if !whole_text {
            allowed &= !self.edge_context_unsafe_mask;
        }
        if (used_mask & !allowed) != 0 {
            return None;
        }
        if (used_mask & self.fallback_first_mask) == 0
            || (used_mask & self.fallback_second_mask) == 0
        {
            return None;
        }

        let raw_max_spans =
            (n / BYTES_PER_DIRTY_SPAN_BUDGET).clamp(INLINE_DIRTY_SPANS, MAX_RAW_DIRTY_SPANS);
        let pad = usize::from(self.segment_pad);
        let mut inline = [(0_u32, 0_u32); INLINE_DIRTY_SPANS];
        let mut overflow = Vec::new();
        let mut len = 0_usize;
        let mut dirty_bytes = 0_usize;
        let mut i = 0_usize;
        while i + 1 < n {
            let b0 = bytes[i];
            if b0 >= ASCII_START
                && has_byte(
                    self.fallback_next_mask[usize::from(b0 - ASCII_START)],
                    bytes[i + 1],
                )
            {
                let start = i.saturating_sub(pad);
                let end = (i + 2).saturating_add(pad).min(n);
                #[expect(clippy::cast_possible_truncation, reason = "n verified <= u32::MAX above")]
                let (start_u32, end_u32) = (start as u32, end as u32);
                if len > 0 {
                    let last = if overflow.is_empty() {
                        &mut inline[len - 1]
                    } else {
                        &mut overflow[len - 1]
                    };
                    if start <= last.1 as usize {
                        if end > last.1 as usize {
                            dirty_bytes += end - last.1 as usize;
                            last.1 = end_u32;
                            if len > INLINE_DIRTY_SPANS && dirty_bytes > n / 2 {
                                return None;
                            }
                        }
                        i += 1;
                        continue;
                    }
                }
                if len == raw_max_spans {
                    return None;
                }
                let next_dirty_bytes = dirty_bytes + (end - start);
                if len >= INLINE_DIRTY_SPANS && next_dirty_bytes > n / 2 {
                    return None;
                }
                if len < INLINE_DIRTY_SPANS {
                    inline[len] = (start_u32, end_u32);
                } else {
                    if overflow.is_empty() {
                        overflow.reserve(INLINE_DIRTY_SPANS * 2);
                        overflow.extend_from_slice(&inline);
                    }
                    overflow.push((start_u32, end_u32));
                }
                len += 1;
                dirty_bytes = next_dirty_bytes;
            }
            i += 1;
        }
        if len == 0 {
            return None;
        }
        if len > MAX_DIRTY_SPANS {
            dirty_bytes = coalesce_dirty_spans(&mut overflow, n)?;
            len = overflow.len();
        } else if n.saturating_sub(dirty_bytes) < MIN_SEGMENT_CLEAN_BYTES
            || (len > INLINE_DIRTY_SPANS && dirty_bytes > n / 2)
        {
            return None;
        }
        Some(SegmentPlan {
            inline,
            overflow,
            len,
            dirty_bytes,
        })
    }

    #[inline(always)]
    pub(crate) const fn segment_guard(&self) -> u8 {
        self.segment_guard
    }

    #[inline(always)]
    pub(crate) const fn glyph_id(&self, idx: usize) -> u16 {
        self.glyph_id[idx]
    }

    #[inline(always)]
    pub(crate) const fn base_x_advance(&self, idx: usize) -> i32 {
        self.base_x_advance[idx]
    }

    #[inline]
    pub(crate) fn pair_delta(&self, left: u8, right: u8) -> i32 {
        if !has_byte(self.kern_first_mask, left) || !has_byte(self.kern_second_mask, right) {
            return 0;
        }
        let idx = usize::from(left - ASCII_START);
        let start = usize::from(self.kern_offsets[idx]);
        let end = usize::from(self.kern_offsets[idx + 1]);
        let rights = &self.kern_right[start..end];
        if rights.len() <= 16 {
            for (i, &r) in rights.iter().enumerate() {
                if r == right {
                    return self.kern_delta[start + i];
                }
                if r > right {
                    return 0;
                }
            }
            0
        } else {
            rights
                .binary_search(&right)
                .map_or(0, |pos| self.kern_delta[start + pos])
        }
    }

    #[inline]
    pub(crate) fn normalized_coords(&self) -> &[harfrust::NormalizedCoord] {
        &self.normalized_coords
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        self.kern_right.len() * size_of::<u8>()
            + self.kern_delta.len() * size_of::<i32>()
            + self.normalized_coords.len() * size_of::<harfrust::NormalizedCoord>()
    }

    /// Audits OpenType/AAT tables and probes all 95 printable ASCII bytes plus `\r`/`\n` through
    /// `harf_shaper` under `shaper_plan`.
    pub(crate) fn build(
        font_data: &[u8],
        font_index: u32,
        harf_shaper: &harfrust::Shaper<'_>,
        shaper_plan: &harfrust::ShapePlan,
        language: Option<&harfrust::Language>,
        features: &[harfrust::Feature],
        mut buffer: harfrust::UnicodeBuffer,
    ) -> (Option<Box<Self>>, harfrust::UnicodeBuffer) {
        let built = build_inner(
            font_data,
            font_index,
            harf_shaper,
            shaper_plan,
            language,
            features,
            &mut buffer,
        );
        (built, buffer)
    }
}

struct AuditState {
    eligible: u128,
    ctx_unsafe: u128,
    edge_unsafe: u128,
    fallback_next_mask: [u128; ASCII_COUNT],
    pair_deltas: Option<Vec<i32>>,
    any_skip_non_marks: bool,
    nested_unsafe: bool,
    max_back: u8,
    max_look: u8,
    max_input_tail: u8,
}

#[inline]
fn bump_u8(dst: &mut u8, val: usize) {
    let clamped = u8::try_from(val).unwrap_or(u8::MAX);
    if clamped > *dst {
        *dst = clamped;
    }
}

struct LangSysResult {
    lookups: Vec<u16>,
    has_optional_kern: bool,
    has_any_kern: bool,
    has_rvrn_lookups: bool,
}

fn build_inner(
    font_data: &[u8],
    font_index: u32,
    harf_shaper: &harfrust::Shaper<'_>,
    shaper_plan: &harfrust::ShapePlan,
    language: Option<&harfrust::Language>,
    features: &[harfrust::Feature],
    buffer: &mut harfrust::UnicodeBuffer,
) -> Option<Box<AsciiShapeTable>> {
    if features.iter().any(|f| f.start != 0 || f.end != u32::MAX) {
        return None;
    }
    let font = FontRef::from_index(font_data, font_index).ok()?;
    if [b"morx", b"mort", b"kerx", b"trak"]
        .iter()
        .any(|t| font.table_data(Tag::new(t)).is_some())
    {
        return None;
    }
    let mut has_horizontal_legacy_kern = false;
    if font.table_data(Tag::new(b"kern")).is_some() {
        for sub in font.kern().ok()?.subtables() {
            let sub = sub.ok()?;
            if sub.is_state_machine() || sub.is_cross_stream() || sub.is_variable() {
                return None;
            }
            if sub.is_horizontal() {
                if !matches!(sub.kind(), Ok(SubtableKind::Format0(_))) {
                    return None;
                }
                has_horizontal_legacy_kern = true;
            }
        }
    }
    let mark_cd = match font.gdef() {
        Ok(gdef) => gdef.glyph_class_def().transpose().ok()?,
        Err(_) if font.table_data(Tag::new(b"GDEF")).is_some() => return None,
        Err(_) => None,
    };
    let is_mark = |g: GlyphId16| mark_cd.as_ref().is_some_and(|cd| cd.get(g) == 3);

    // Probe all 95 printable ASCII characters plus `\r` and `\n` individually through `harfrust`.
    let charmap = font.charmap();
    let mut glyph_id = [0_u16; ASCII_COUNT];
    let mut base_x_advance = [0_i32; ASCII_COUNT];
    let mut slot_gid = [GlyphId16::new(0); TOTAL_SLOTS];
    let mut reachable: Vec<Vec<GlyphId16>> = vec![Vec::new(); TOTAL_SLOTS];
    let mut st = AuditState {
        eligible: 0,
        ctx_unsafe: 0,
        edge_unsafe: 0,
        fallback_next_mask: [0_u128; ASCII_COUNT],
        pair_deltas: None,
        any_skip_non_marks: false,
        nested_unsafe: false,
        max_back: 0,
        max_look: 0,
        max_input_tail: 0,
    };

    for slot in 0..TOTAL_SLOTS {
        let byte = slot_to_byte(slot);
        let cmap_gid = charmap
            .map(u32::from(byte))
            .and_then(|g| u16::try_from(g.to_u32()).ok())
            .map_or(GlyphId16::new(0), GlyphId16::new);
        slot_gid[slot] = cmap_gid;
        reachable[slot].push(cmap_gid);
        let mut probe = core::mem::take(buffer);
        probe.clear();
        probe.set_cluster_level(harfrust::BufferClusterLevel::MonotoneCharacters);
        probe.add(char::from(byte), 0);
        probe.set_direction(harfrust::Direction::LeftToRight);
        probe.set_script(harfrust::script::LATIN);
        if let Some(lang) = language {
            probe.set_language(lang.clone());
        }
        let gbuf = harf_shaper.shape(
            probe,
            harfrust::ShapeOptions::new()
                .plan(Some(shaper_plan))
                .features(features),
        );
        let (infos, positions) = (gbuf.glyph_infos(), gbuf.glyph_positions());
        if infos.len() == 1
            && positions.len() == 1
            && let Ok(gid16) = u16::try_from(infos[0].glyph_id)
        {
            let (sg, pos) = (GlyphId16::new(gid16), positions[0]);
            // Require zero offsets on CR/LF too: `process_shaped_clusters` pushes non-zero-offset
            // glyphs into out-of-line `glyphs` even before eliding newline clusters.
            let offsets_ok = pos.x_offset == 0 && pos.y_offset == 0 && pos.y_advance == 0;
            if offsets_ok && !is_mark(cmap_gid) && !is_mark(sg) {
                st.eligible |= 1_u128 << byte;
                slot_gid[slot] = sg;
                if slot < ASCII_COUNT {
                    glyph_id[slot] = gid16;
                    base_x_advance[slot] = pos.x_advance;
                }
                if sg != cmap_gid {
                    reachable[slot].push(sg);
                }
            }
        }
        *buffer = gbuf.clear();
    }
    if (st.eligible & PRINTABLE_MASK) == 0 {
        return None;
    }

    let active_tags = active_feature_tags(features);
    let coords = harf_shaper.coords();
    let has_nonzero_coords = coords.iter().any(|c| c.to_bits() != 0);

    if font.table_data(Tag::new(b"GSUB")).is_some() {
        audit_gsub(
            &font.gsub().ok()?,
            &active_tags,
            language.is_some(),
            has_nonzero_coords,
            &is_mark,
            &mut reachable,
            &mut st,
        )?;
    }
    if (st.eligible & PRINTABLE_MASK) == 0 {
        return None;
    }

    let (has_optional_gpos_kern, has_any_gpos_kern) =
        if font.table_data(Tag::new(b"GPOS")).is_some() {
            audit_gpos(
                &font.gpos().ok()?,
                &active_tags,
                language.is_some(),
                has_nonzero_coords,
                &slot_gid,
                &mut st,
            )?
        } else {
            (false, false)
        };

    // Fail closed when a font carries both GPOS `kern` and a horizontal legacy `kern` table so
    // required-only vs optional GPOS `kern` precedence can never diverge from HarfRust.
    if has_horizontal_legacy_kern && has_any_gpos_kern {
        return None;
    }

    // Legacy `kern` runs when `kern` is enabled and GPOS has no optional `kern` feature. HarfRust's
    // `machine_kern` sets non-zero `x_offset` on glyph 2, so exclude any non-zero pair.
    if active_tags.contains(&Tag::new(b"kern"))
        && !has_optional_gpos_kern
        && has_horizontal_legacy_kern
    {
        for sub in font.kern().ok()?.subtables() {
            let sub = sub.ok()?;
            if !sub.is_horizontal() {
                continue;
            }
            let SubtableKind::Format0(f0) = sub.kind().ok()? else {
                return None;
            };
            for (s1, &g1) in slot_gid.iter().enumerate() {
                let b1 = slot_to_byte(s1);
                if !has_byte(st.eligible, b1) {
                    continue;
                }
                for (s2, &g2) in slot_gid.iter().enumerate() {
                    let b2 = slot_to_byte(s2);
                    if has_byte(st.eligible, b2)
                        && f0
                            .kerning(GlyphId::from(g1), GlyphId::from(g2))
                            .is_some_and(|d| d != 0)
                    {
                        if s2 >= ASCII_COUNT {
                            st.eligible &= !(1_u128 << b2);
                        } else {
                            st.eligible &= !(1_u128 << b1);
                            break;
                        }
                    }
                }
            }
        }
    }
    if (st.eligible & PRINTABLE_MASK) == 0 {
        return None;
    }

    let mut fallback_first_mask = 0_u128;
    let mut fallback_second_mask = 0_u128;
    for s1 in 0..ASCII_COUNT {
        let b1 = slot_to_byte(s1);
        if !has_byte(st.eligible, b1) {
            st.fallback_next_mask[s1] = 0;
            continue;
        }
        let next = st.fallback_next_mask[s1] & st.eligible;
        st.fallback_next_mask[s1] = next;
        if next != 0 {
            fallback_first_mask |= 1_u128 << b1;
            fallback_second_mask |= next;
        }
    }
    let mut kern_offsets = [0_u16; ASCII_COUNT + 1];
    let (mut kern_right, mut kern_delta, mut kern_first_mask, mut kern_second_mask) =
        (Vec::new(), Vec::new(), 0_u128, 0_u128);
    if let Some(deltas) = st.pair_deltas {
        for s1 in 0..ASCII_COUNT {
            kern_offsets[s1] = u16::try_from(kern_right.len()).ok()?;
            let b1 = slot_to_byte(s1);
            if !has_byte(st.eligible, b1) {
                continue;
            }
            for (s2, &d) in deltas[s1 * ASCII_COUNT..(s1 + 1) * ASCII_COUNT]
                .iter()
                .enumerate()
            {
                let b2 = slot_to_byte(s2);
                if d != 0 && has_byte(st.eligible, b2) {
                    kern_first_mask |= 1_u128 << b1;
                    kern_second_mask |= 1_u128 << b2;
                    kern_right.push(b2);
                    kern_delta.push(d);
                }
            }
        }
        kern_offsets[ASCII_COUNT] = u16::try_from(kern_right.len()).ok()?;
    }

    let (segment_guard, segment_pad) = if st.any_skip_non_marks || st.nested_unsafe {
        (0_u8, 0_u8)
    } else {
        let guard = st.max_back.saturating_add(st.max_look).max(1);
        let extra_in = st.max_input_tail.saturating_sub(1);
        // +1 keeps even the innermost byte of the left guard strictly before `core_start`.
        let pad = guard.saturating_add(extra_in).saturating_add(1);
        if pad <= MAX_SEGMENT_PAD {
            (guard, pad)
        } else {
            (0_u8, 0_u8)
        }
    };

    Some(Box::new(AsciiShapeTable {
        eligible_mask: st.eligible,
        non_ascii_context_unsafe_mask: st.ctx_unsafe & st.eligible,
        edge_context_unsafe_mask: st.edge_unsafe & st.eligible,
        fallback_first_mask,
        fallback_second_mask,
        fallback_next_mask: st.fallback_next_mask,
        kern_first_mask,
        kern_second_mask,
        glyph_id,
        base_x_advance,
        kern_offsets,
        kern_right: kern_right.into_boxed_slice(),
        kern_delta: kern_delta.into_boxed_slice(),
        normalized_coords: coords.into(),
        segment_guard,
        segment_pad,
    }))
}

fn active_feature_tags(user_features: &[harfrust::Feature]) -> Vec<Tag> {
    let mut tags: Vec<Tag> = [
        b"abvm", b"blwm", b"calt", b"ccmp", b"clig", b"curs", b"dist", b"kern", b"liga", b"locl",
        b"ltra", b"ltrm", b"mark", b"mkmk", b"rand", b"rclt", b"rlig", b"rvrn", b"Harf", b"HARF",
        b"Buzz", b"BUZZ",
    ]
    .into_iter()
    .map(Tag::new)
    .collect();
    for feat in user_features {
        if feat.value != 0 {
            if !tags.contains(&feat.tag) {
                tags.push(feat.tag);
            }
        } else {
            tags.retain(|&t| t != feat.tag);
        }
    }
    tags
}

fn select_latin<'a>(sl: &ScriptList<'a>) -> Option<Option<Script<'a>>> {
    let Some(sel) = sl.select(&[Tag::new(b"latn")]) else {
        return Some(None);
    };
    let rec = sl.script_records().get(usize::from(sel.index))?;
    Some(Some(rec.script(sl.offset_data()).ok()?))
}

/// Selects the default `LangSys` matching `harfrust` (`hb/ot/mod.rs:530-546`): tries a named
/// `'dflt'` record first, falling back to `default_lang_sys`.
fn select_default_lang_sys<'a>(script: &Script<'a>) -> Option<Option<LangSys<'a>>> {
    if let Some(idx) = script.lang_sys_index_for_tag(Tag::new(b"dflt")) {
        let rec = script.lang_sys_records().get(usize::from(idx))?;
        return Some(Some(rec.lang_sys(script.offset_data()).ok()?));
    }
    match script.default_lang_sys() {
        Some(res) => Some(Some(res.ok()?)),
        None => Some(None),
    }
}

fn lang_sys_lookups(
    lang_sys: &LangSys<'_>,
    fl: &FeatureList<'_>,
    active_tags: &[Tag],
) -> Option<LangSysResult> {
    let (fl_data, records) = (fl.offset_data(), fl.feature_records());
    let mut lookups = Vec::new();
    let mut has_optional_kern = false;
    let mut has_any_kern = false;
    let mut has_rvrn_lookups = false;
    let kern_tag = Tag::new(b"kern");
    let rvrn_tag = Tag::new(b"rvrn");

    let mut add = |fi: u16, req: bool| -> Option<()> {
        let rec = records.get(usize::from(fi))?;
        let tag = rec.feature_tag();
        if !req && !active_tags.contains(&tag) {
            return Some(());
        }
        if tag == kern_tag {
            has_any_kern = true;
            if !req {
                has_optional_kern = true;
            }
        }
        let feat = rec.feature(fl_data).ok()?;
        let indices = feat.lookup_list_indices();
        if tag == rvrn_tag && !indices.is_empty() {
            has_rvrn_lookups = true;
        }
        lookups.extend(indices.iter().map(|i| i.get()));
        Some(())
    };
    if lang_sys.required_feature_index() != 0xFFFF {
        add(lang_sys.required_feature_index(), true)?;
    }
    for fi in lang_sys.feature_indices() {
        add(fi.get(), false)?;
    }
    lookups.sort_unstable();
    lookups.dedup();
    Some(LangSysResult {
        lookups,
        has_optional_kern,
        has_any_kern,
        has_rvrn_lookups,
    })
}

fn covered_mask(sets: &[Vec<GlyphId16>], cov: &CoverageTable<'_>, eligible: u128) -> u128 {
    let mut mask = 0_u128;
    for (slot, gids) in sets.iter().enumerate() {
        let b = slot_to_byte(slot);
        if has_byte(eligible, b) && gids.iter().any(|&g| cov.get(g).is_some()) {
            mask |= 1_u128 << b;
        }
    }
    mask
}

fn glyph_mask(sets: &[Vec<GlyphId16>], gid: GlyphId16, eligible: u128) -> u128 {
    let mut mask = 0_u128;
    for (slot, gids) in sets.iter().enumerate() {
        let b = slot_to_byte(slot);
        if has_byte(eligible, b) && gids.contains(&gid) {
            mask |= 1_u128 << b;
        }
    }
    mask
}

fn class_mask(sets: &[Vec<GlyphId16>], cd: &ClassDef<'_>, class: u16, eligible: u128) -> u128 {
    let mut mask = 0_u128;
    for (slot, gids) in sets.iter().enumerate() {
        let b = slot_to_byte(slot);
        if has_byte(eligible, b) && gids.iter().any(|&g| cd.get(g) == class) {
            mask |= 1_u128 << b;
        }
    }
    mask
}

fn record_pair_masks(left_mask: u128, right_mask: u128, st: &mut AuditState) {
    let left = left_mask & st.eligible;
    let right = right_mask & st.eligible;
    if left == 0 || right == 0 {
        return;
    }
    let non_printable = left & !PRINTABLE_MASK;
    if non_printable != 0 {
        st.eligible &= !non_printable;
    }
    let printable_left = left & PRINTABLE_MASK;
    for s1 in 0..ASCII_COUNT {
        if has_byte(printable_left, slot_to_byte(s1)) {
            st.fallback_next_mask[s1] |= right;
        }
    }
}

fn audit_rule_masks(
    in0: u128,
    backtrack: impl Iterator<Item = Result<u128, ReadError>>,
    rest_inputs: impl Iterator<Item = Result<u128, ReadError>>,
    lookahead: impl Iterator<Item = Result<u128, ReadError>>,
    skips: bool,
    st: &mut AuditState,
) -> Option<()> {
    let hits = in0 & st.eligible;
    if hits == 0 {
        return Some(());
    }
    let mut first_rest = None;
    for m in rest_inputs {
        let m = m.ok()?;
        if m == 0 {
            return Some(());
        }
        if first_rest.is_none() {
            first_rest = Some(m);
        }
    }
    let mut first_back = None;
    for m in backtrack {
        let m = m.ok()?;
        if m == 0 {
            st.ctx_unsafe |= hits;
            return Some(());
        }
        if first_back.is_none() {
            first_back = Some(m);
        }
    }
    let mut first_look = None;
    for m in lookahead {
        let m = m.ok()?;
        if m == 0 {
            st.ctx_unsafe |= hits;
            return Some(());
        }
        if first_look.is_none() {
            first_look = Some(m);
        }
    }
    if skips {
        st.eligible &= !hits;
        return Some(());
    }
    if let Some(in1) = first_rest {
        record_pair_masks(hits, in1, st);
        return Some(());
    }
    match (first_back, first_look) {
        (Some(b0), Some(l0)) => {
            let b_space = has_byte(b0, b' ');
            let l_space = has_byte(l0, b' ');
            let pick_back = if b_space != l_space {
                !b_space
            } else {
                b0.count_ones() <= l0.count_ones()
            };
            if pick_back {
                record_pair_masks(b0, hits, st);
            } else {
                record_pair_masks(hits, l0, st);
            }
            st.edge_unsafe |= hits;
        }
        (Some(b0), None) => {
            record_pair_masks(b0, hits, st);
            st.edge_unsafe |= hits;
        }
        (None, Some(l0)) => {
            record_pair_masks(hits, l0, st);
            st.edge_unsafe |= hits;
        }
        (None, None) => {
            st.eligible &= !hits;
        }
    }
    Some(())
}

fn audit_seq(
    ctx: &SequenceContext<'_>,
    sets: &[Vec<GlyphId16>],
    skips: bool,
    audit_nested: &mut impl FnMut(&[SequenceLookupRecord], &mut AuditState) -> Option<()>,
    st: &mut AuditState,
) -> Option<()> {
    match ctx {
        SequenceContext::Format1(f1) => {
            let rule_sets = f1.seq_rule_sets();
            for rs in rule_sets.iter().flatten() {
                let rs = rs.ok()?;
                for rule in rs.seq_rules().iter() {
                    let rule = rule.ok()?;
                    bump_u8(&mut st.max_input_tail, rule.input_sequence().len());
                    audit_nested(rule.seq_lookup_records(), st)?;
                }
            }
            let cov = f1.coverage().ok()?;
            if covered_mask(sets, &cov, st.eligible) == 0 {
                return Some(());
            }
            for (slot, gids) in sets.iter().enumerate() {
                let b = slot_to_byte(slot);
                if !has_byte(st.eligible, b) {
                    continue;
                }
                let in0 = 1_u128 << b;
                for &g in gids {
                    if !has_byte(st.eligible, b) {
                        break;
                    }
                    let Some(ci) = cov.get(g) else { continue };
                    let idx = usize::from(ci);
                    if idx >= rule_sets.len() {
                        continue;
                    }
                    let Some(rs) = rule_sets.get(idx) else {
                        continue;
                    };
                    let rs = rs.ok()?;
                    for rule in rs.seq_rules().iter() {
                        let rule = rule.ok()?;
                        if rule.seq_lookup_records().is_empty() {
                            continue;
                        }
                        let eligible = st.eligible;
                        audit_rule_masks(
                            in0,
                            core::iter::empty(),
                            rule.input_sequence()
                                .iter()
                                .map(|gid| Ok(glyph_mask(sets, gid.get(), eligible))),
                            core::iter::empty(),
                            skips,
                            st,
                        )?;
                    }
                }
            }
        }
        SequenceContext::Format2(f2) => {
            let rule_sets = f2.class_seq_rule_sets();
            for rs in rule_sets.iter().flatten() {
                let rs = rs.ok()?;
                for rule in rs.class_seq_rules().iter() {
                    let rule = rule.ok()?;
                    bump_u8(&mut st.max_input_tail, rule.input_sequence().len());
                    audit_nested(rule.seq_lookup_records(), st)?;
                }
            }
            let cov = f2.coverage().ok()?;
            if covered_mask(sets, &cov, st.eligible) == 0 {
                return Some(());
            }
            let cd = f2.class_def().ok()?;
            for (slot, gids) in sets.iter().enumerate() {
                let b = slot_to_byte(slot);
                if !has_byte(st.eligible, b) {
                    continue;
                }
                let in0 = 1_u128 << b;
                for &g in gids {
                    if !has_byte(st.eligible, b) {
                        break;
                    }
                    if cov.get(g).is_none() {
                        continue;
                    }
                    let cls = usize::from(cd.get(g));
                    if cls >= rule_sets.len() {
                        continue;
                    }
                    let Some(rs) = rule_sets.get(cls) else {
                        continue;
                    };
                    let rs = rs.ok()?;
                    for rule in rs.class_seq_rules().iter() {
                        let rule = rule.ok()?;
                        if rule.seq_lookup_records().is_empty() {
                            continue;
                        }
                        let eligible = st.eligible;
                        audit_rule_masks(
                            in0,
                            core::iter::empty(),
                            rule.input_sequence()
                                .iter()
                                .map(|c| Ok(class_mask(sets, &cd, c.get(), eligible))),
                            core::iter::empty(),
                            skips,
                            st,
                        )?;
                    }
                }
            }
        }
        SequenceContext::Format3(f3) => {
            bump_u8(
                &mut st.max_input_tail,
                f3.coverages().len().saturating_sub(1),
            );
            audit_nested(f3.seq_lookup_records(), st)?;
            if f3.seq_lookup_records().is_empty() {
                return Some(());
            }
            let mut it = f3.coverages().iter();
            let first = it.next()?.ok()?;
            let in0 = covered_mask(sets, &first, st.eligible);
            if in0 == 0 {
                return Some(());
            }
            let eligible = st.eligible;
            audit_rule_masks(
                in0,
                core::iter::empty(),
                it.map(|c| c.map(|cov| covered_mask(sets, &cov, eligible))),
                core::iter::empty(),
                skips,
                st,
            )?;
        }
    }
    Some(())
}

fn audit_chained(
    ctx: &ChainedSequenceContext<'_>,
    sets: &[Vec<GlyphId16>],
    skips: bool,
    audit_nested: &mut impl FnMut(&[SequenceLookupRecord], &mut AuditState) -> Option<()>,
    st: &mut AuditState,
) -> Option<()> {
    match ctx {
        ChainedSequenceContext::Format1(f1) => {
            let rule_sets = f1.chained_seq_rule_sets();
            for rs in rule_sets.iter().flatten() {
                let rs = rs.ok()?;
                for rule in rs.chained_seq_rules().iter() {
                    let rule = rule.ok()?;
                    bump_u8(&mut st.max_back, rule.backtrack_sequence().len());
                    bump_u8(&mut st.max_input_tail, rule.input_sequence().len());
                    bump_u8(&mut st.max_look, rule.lookahead_sequence().len());
                    audit_nested(rule.seq_lookup_records(), st)?;
                }
            }
            let cov = f1.coverage().ok()?;
            if covered_mask(sets, &cov, st.eligible) == 0 {
                return Some(());
            }
            for (slot, gids) in sets.iter().enumerate() {
                let b = slot_to_byte(slot);
                if !has_byte(st.eligible, b) {
                    continue;
                }
                let in0 = 1_u128 << b;
                for &g in gids {
                    if !has_byte(st.eligible, b) {
                        break;
                    }
                    let Some(ci) = cov.get(g) else { continue };
                    let idx = usize::from(ci);
                    if idx >= rule_sets.len() {
                        continue;
                    }
                    let Some(rs) = rule_sets.get(idx) else {
                        continue;
                    };
                    let rs = rs.ok()?;
                    for rule in rs.chained_seq_rules().iter() {
                        let rule = rule.ok()?;
                        if rule.seq_lookup_records().is_empty() {
                            continue;
                        }
                        let eligible = st.eligible;
                        audit_rule_masks(
                            in0,
                            rule.backtrack_sequence()
                                .iter()
                                .map(|gid| Ok(glyph_mask(sets, gid.get(), ALL_AUDITED_MASK))),
                            rule.input_sequence()
                                .iter()
                                .map(|gid| Ok(glyph_mask(sets, gid.get(), eligible))),
                            rule.lookahead_sequence()
                                .iter()
                                .map(|gid| Ok(glyph_mask(sets, gid.get(), ALL_AUDITED_MASK))),
                            skips,
                            st,
                        )?;
                    }
                }
            }
        }
        ChainedSequenceContext::Format2(f2) => {
            let rule_sets = f2.chained_class_seq_rule_sets();
            for rs in rule_sets.iter().flatten() {
                let rs = rs.ok()?;
                for rule in rs.chained_class_seq_rules().iter() {
                    let rule = rule.ok()?;
                    bump_u8(&mut st.max_back, rule.backtrack_sequence().len());
                    bump_u8(&mut st.max_input_tail, rule.input_sequence().len());
                    bump_u8(&mut st.max_look, rule.lookahead_sequence().len());
                    audit_nested(rule.seq_lookup_records(), st)?;
                }
            }
            let cov = f2.coverage().ok()?;
            if covered_mask(sets, &cov, st.eligible) == 0 {
                return Some(());
            }
            let bcd = f2.backtrack_class_def().ok()?;
            let icd = f2.input_class_def().ok()?;
            let lcd = f2.lookahead_class_def().ok()?;
            for (slot, gids) in sets.iter().enumerate() {
                let b = slot_to_byte(slot);
                if !has_byte(st.eligible, b) {
                    continue;
                }
                let in0 = 1_u128 << b;
                for &g in gids {
                    if !has_byte(st.eligible, b) {
                        break;
                    }
                    if cov.get(g).is_none() {
                        continue;
                    }
                    let cls = usize::from(icd.get(g));
                    if cls >= rule_sets.len() {
                        continue;
                    }
                    let Some(rs) = rule_sets.get(cls) else {
                        continue;
                    };
                    let rs = rs.ok()?;
                    for rule in rs.chained_class_seq_rules().iter() {
                        let rule = rule.ok()?;
                        if rule.seq_lookup_records().is_empty() {
                            continue;
                        }
                        let eligible = st.eligible;
                        audit_rule_masks(
                            in0,
                            rule.backtrack_sequence()
                                .iter()
                                .map(|c| Ok(class_mask(sets, &bcd, c.get(), ALL_AUDITED_MASK))),
                            rule.input_sequence()
                                .iter()
                                .map(|c| Ok(class_mask(sets, &icd, c.get(), eligible))),
                            rule.lookahead_sequence()
                                .iter()
                                .map(|c| Ok(class_mask(sets, &lcd, c.get(), ALL_AUDITED_MASK))),
                            skips,
                            st,
                        )?;
                    }
                }
            }
        }
        ChainedSequenceContext::Format3(f3) => {
            bump_u8(&mut st.max_back, f3.backtrack_coverages().len());
            bump_u8(
                &mut st.max_input_tail,
                f3.input_coverages().len().saturating_sub(1),
            );
            bump_u8(&mut st.max_look, f3.lookahead_coverages().len());
            audit_nested(f3.seq_lookup_records(), st)?;
            if f3.seq_lookup_records().is_empty() {
                return Some(());
            }
            let mut it = f3.input_coverages().iter();
            let first = it.next()?.ok()?;
            let in0 = covered_mask(sets, &first, st.eligible);
            if in0 == 0 {
                return Some(());
            }
            let eligible = st.eligible;
            audit_rule_masks(
                in0,
                f3.backtrack_coverages()
                    .iter()
                    .map(|c| c.map(|cov| covered_mask(sets, &cov, ALL_AUDITED_MASK))),
                it.map(|c| c.map(|cov| covered_mask(sets, &cov, eligible))),
                f3.lookahead_coverages()
                    .iter()
                    .map(|c| c.map(|cov| covered_mask(sets, &cov, ALL_AUDITED_MASK))),
                skips,
                st,
            )?;
        }
    }
    Some(())
}

fn audit_gsub(
    gsub: &gsub::Gsub<'_>,
    active_tags: &[Tag],
    has_language: bool,
    has_nonzero_coords: bool,
    is_mark: &impl Fn(GlyphId16) -> bool,
    reachable: &mut [Vec<GlyphId16>],
    st: &mut AuditState,
) -> Option<()> {
    // Match HarfRust `hb/face.rs:185-204`: skip `FeatureVariations` when coords are empty/default;
    // fail closed cleanly when non-default variation coords meet a `FeatureVariations` table.
    if has_nonzero_coords && gsub.feature_variations().is_some() {
        return None;
    }
    let Some(script) = select_latin(&gsub.script_list().ok()?)? else {
        return Some(());
    };
    let (fl, ll) = (gsub.feature_list().ok()?, gsub.lookup_list().ok()?);

    let mut active = Vec::new();
    if let Some(dflt) = select_default_lang_sys(&script)? {
        let res = lang_sys_lookups(&dflt, &fl, active_tags)?;
        // HarfRust executes `rvrn` in an earlier stage before ordinary GSUB lookups; fail closed
        // whenever an active `rvrn` feature has lookups.
        if res.has_rvrn_lookups {
            return None;
        }
        active.extend(res.lookups);
    }
    if has_language {
        let s_data = script.offset_data();
        for rec in script.lang_sys_records() {
            let res = lang_sys_lookups(&rec.lang_sys(s_data).ok()?, &fl, active_tags)?;
            if res.has_rvrn_lookups {
                return None;
            }
            active.extend(res.lookups);
        }
        if let Some(dflt) = script.default_lang_sys() {
            let res = lang_sys_lookups(&dflt.ok()?, &fl, active_tags)?;
            if res.has_rvrn_lookups {
                return None;
            }
            active.extend(res.lookups);
        }
    }
    active.sort_unstable();
    active.dedup();

    let lookups = ll.lookups();
    let mut audit_nested_gsub =
        |records: &[SequenceLookupRecord], st: &mut AuditState| -> Option<()> {
            for rec in records {
                let Ok(sub_lookup) = lookups.get(usize::from(rec.lookup_list_index())) else {
                    st.nested_unsafe = true;
                    continue;
                };
                let sub_flag = sub_lookup.lookup_flag();
                if sub_flag.contains(LookupFlag::IGNORE_BASE_GLYPHS)
                    || sub_flag.contains(LookupFlag::IGNORE_LIGATURES)
                {
                    st.any_skip_non_marks = true;
                    continue;
                }
                match sub_lookup.subtables().ok()? {
                    SubstitutionSubtables::EmptyExtension | SubstitutionSubtables::Single(_) => {}
                    SubstitutionSubtables::Ligature(subs) => {
                        let seq_idx = usize::from(rec.sequence_index());
                        for sub in subs.iter() {
                            let sub = sub.ok()?;
                            for lset in sub.ligature_sets().iter() {
                                let lset = lset.ok()?;
                                for lig in lset.ligatures().iter() {
                                    let comps = lig.ok()?.component_glyph_ids().len();
                                    bump_u8(&mut st.max_input_tail, seq_idx.saturating_add(comps));
                                }
                            }
                        }
                    }
                    SubstitutionSubtables::Multiple(_)
                    | SubstitutionSubtables::Alternate(_)
                    | SubstitutionSubtables::Contextual(_)
                    | SubstitutionSubtables::ChainContextual(_)
                    | SubstitutionSubtables::Reverse(_) => {
                        st.nested_unsafe = true;
                    }
                }
            }
            Some(())
        };
    for idx in active {
        let lookup = lookups.get(usize::from(idx)).ok()?;
        let flag = lookup.lookup_flag();
        let skips = flag.contains(LookupFlag::IGNORE_BASE_GLYPHS)
            || flag.contains(LookupFlag::IGNORE_LIGATURES);
        if skips {
            st.any_skip_non_marks = true;
        }
        match lookup.subtables().ok()? {
            SubstitutionSubtables::EmptyExtension => {}
            SubstitutionSubtables::Single(subs) => {
                for sub in subs.iter() {
                    let sub = sub.ok()?;
                    for slot in 0..TOTAL_SLOTS {
                        let b = slot_to_byte(slot);
                        if !has_byte(st.eligible, b) {
                            continue;
                        }
                        for i in 0..reachable[slot].len() {
                            let g = reachable[slot][i];
                            let next = match &sub {
                                SingleSubst::Format1(f1) => f1.coverage().ok()?.get(g).map(|_| {
                                    GlyphId16::new(
                                        g.to_u16().wrapping_add_signed(f1.delta_glyph_id()),
                                    )
                                }),
                                SingleSubst::Format2(f2) => match f2.coverage().ok()?.get(g) {
                                    Some(ci) => {
                                        Some(f2.substitute_glyph_ids().get(usize::from(ci))?.get())
                                    }
                                    None => None,
                                },
                            };
                            if let Some(next) = next {
                                if is_mark(next) {
                                    st.eligible &= !(1_u128 << b);
                                    break;
                                }
                                if !reachable[slot].contains(&next) {
                                    reachable[slot].push(next);
                                }
                            }
                        }
                    }
                }
            }
            SubstitutionSubtables::Multiple(subs) => {
                for sub in subs.iter() {
                    st.eligible &=
                        !covered_mask(reachable, &sub.ok()?.coverage().ok()?, st.eligible);
                }
            }
            SubstitutionSubtables::Alternate(subs) => {
                for sub in subs.iter() {
                    st.eligible &=
                        !covered_mask(reachable, &sub.ok()?.coverage().ok()?, st.eligible);
                }
            }
            SubstitutionSubtables::Ligature(subs) => {
                for sub in subs.iter() {
                    let sub = sub.ok()?;
                    let lsets = sub.ligature_sets();
                    for lset in lsets.iter() {
                        let lset = lset.ok()?;
                        for lig in lset.ligatures().iter() {
                            bump_u8(
                                &mut st.max_input_tail,
                                lig.ok()?.component_glyph_ids().len(),
                            );
                        }
                    }
                    let cov = sub.coverage().ok()?;
                    if skips {
                        st.eligible &= !covered_mask(reachable, &cov, st.eligible);
                        continue;
                    }
                    for s1 in 0..TOTAL_SLOTS {
                        let b1 = slot_to_byte(s1);
                        if !has_byte(st.eligible, b1) {
                            continue;
                        }
                        for &g1 in &reachable[s1] {
                            let Some(ci) = cov.get(g1) else { continue };
                            for lig in lsets.get(usize::from(ci)).ok()?.ligatures().iter() {
                                let lig = lig.ok()?;
                                let Some(c0) = lig.component_glyph_ids().first() else {
                                    st.eligible &= !(1_u128 << b1);
                                    continue;
                                };
                                let mut right_mask = 0_u128;
                                for (s2, gids2) in reachable.iter().enumerate() {
                                    let b2 = slot_to_byte(s2);
                                    if has_byte(st.eligible, b2) && gids2.contains(&c0.get()) {
                                        right_mask |= 1_u128 << b2;
                                    }
                                }
                                if right_mask != 0 {
                                    record_pair_masks(1_u128 << b1, right_mask, st);
                                }
                            }
                        }
                    }
                }
            }
            SubstitutionSubtables::Contextual(subs) => {
                for sub in subs.iter() {
                    audit_seq(&sub.ok()?, reachable, skips, &mut audit_nested_gsub, st)?;
                }
            }
            SubstitutionSubtables::ChainContextual(subs) => {
                for sub in subs.iter() {
                    audit_chained(&sub.ok()?, reachable, skips, &mut audit_nested_gsub, st)?;
                }
            }
            SubstitutionSubtables::Reverse(subs) => {
                for sub in subs.iter() {
                    let sub = sub.ok()?;
                    bump_u8(&mut st.max_back, sub.backtrack_coverages().len());
                    bump_u8(&mut st.max_look, sub.lookahead_coverages().len());
                    let in0 = covered_mask(reachable, &sub.coverage().ok()?, st.eligible);
                    if in0 == 0 {
                        continue;
                    }
                    audit_rule_masks(
                        in0,
                        sub.backtrack_coverages()
                            .iter()
                            .map(|c| c.map(|cov| covered_mask(reachable, &cov, ALL_AUDITED_MASK))),
                        core::iter::empty(),
                        sub.lookahead_coverages()
                            .iter()
                            .map(|c| c.map(|cov| covered_mask(reachable, &cov, ALL_AUDITED_MASK))),
                        skips,
                        st,
                    )?;
                }
            }
        }
    }
    Some(())
}

fn record_pair(s1: usize, s2: usize, val1: Value, eligible: &mut u128, deltas: &mut [i32]) -> bool {
    if val1.x_placement != 0 || val1.y_placement != 0 {
        return true;
    }
    if val1.x_advance != 0 {
        if s1 >= ASCII_COUNT {
            return true;
        }
        if s2 >= ASCII_COUNT {
            *eligible &= !(1_u128 << slot_to_byte(s2));
        } else {
            deltas[s1 * ASCII_COUNT + s2] += i32::from(val1.x_advance);
        }
    }
    false
}

fn audit_gpos(
    gpos: &gpos::Gpos<'_>,
    active_tags: &[Tag],
    has_language: bool,
    has_nonzero_coords: bool,
    slot_gid: &[GlyphId16; TOTAL_SLOTS],
    st: &mut AuditState,
) -> Option<(bool, bool)> {
    // Match HarfRust `hb/face.rs:185-204`: skip `FeatureVariations` when coords are empty/default;
    // fail closed cleanly when non-default variation coords meet a `FeatureVariations` table.
    if has_nonzero_coords && gpos.feature_variations().is_some() {
        return None;
    }
    let Some(script) = select_latin(&gpos.script_list().ok()?)? else {
        return Some((false, false));
    };
    let (fl, ll) = (gpos.feature_list().ok()?, gpos.lookup_list().ok()?);
    let dflt = match select_default_lang_sys(&script)? {
        Some(ls) => lang_sys_lookups(&ls, &fl, active_tags)?,
        None => LangSysResult {
            lookups: Vec::new(),
            has_optional_kern: false,
            has_any_kern: false,
            has_rvrn_lookups: false,
        },
    };
    let lookups = ll.lookups();
    let is_pair = |idx: u16| -> Option<bool> {
        Some(matches!(
            lookups.get(usize::from(idx)).ok()?.subtables().ok()?,
            PositionSubtables::Pair(_)
        ))
    };

    let mut active = dflt.lookups.clone();
    let mut has_any_kern = dflt.has_any_kern;
    if has_language && !script.lang_sys_records().is_empty() {
        let mut dflt_pair = Vec::new();
        for &i in &dflt.lookups {
            if is_pair(i)? {
                dflt_pair.push(i);
            }
        }
        let mut check_alt_lang_sys = |ls: &LangSys<'_>| -> Option<()> {
            let res = lang_sys_lookups(ls, &fl, active_tags)?;
            has_any_kern |= res.has_any_kern;
            if res.has_optional_kern != dflt.has_optional_kern {
                return None;
            }
            let mut ls_pair = Vec::new();
            for &i in &res.lookups {
                if is_pair(i)? {
                    ls_pair.push(i);
                } else {
                    active.push(i);
                }
            }
            if ls_pair != dflt_pair {
                return None;
            }
            Some(())
        };
        let s_data = script.offset_data();
        for rec in script.lang_sys_records() {
            check_alt_lang_sys(&rec.lang_sys(s_data).ok()?)?;
        }
        if let Some(base_dflt) = script.default_lang_sys() {
            check_alt_lang_sys(&base_dflt.ok()?)?;
        }
        active.sort_unstable();
        active.dedup();
    }

    let sets: Vec<Vec<GlyphId16>> = slot_gid.iter().map(|&g| vec![g]).collect();
    let empty_ctx = ValueContext::default();
    let mut audit_nested_gpos =
        |records: &[SequenceLookupRecord], st: &mut AuditState| -> Option<()> {
            for rec in records {
                let Ok(sub_lookup) = lookups.get(usize::from(rec.lookup_list_index())) else {
                    st.nested_unsafe = true;
                    continue;
                };
                let sub_flag = sub_lookup.lookup_flag();
                if sub_flag.contains(LookupFlag::IGNORE_BASE_GLYPHS)
                    || sub_flag.contains(LookupFlag::IGNORE_LIGATURES)
                {
                    st.any_skip_non_marks = true;
                    continue;
                }
                match sub_lookup.subtables().ok()? {
                    PositionSubtables::EmptyExtension | PositionSubtables::Single(_) => {}
                    PositionSubtables::Pair(_) => {
                        let reach = usize::from(rec.sequence_index()).saturating_add(1);
                        bump_u8(&mut st.max_look, reach);
                        bump_u8(&mut st.max_input_tail, reach);
                    }
                    PositionSubtables::Cursive(_)
                    | PositionSubtables::MarkToBase(_)
                    | PositionSubtables::MarkToLig(_)
                    | PositionSubtables::MarkToMark(_)
                    | PositionSubtables::Contextual(_)
                    | PositionSubtables::ChainContextual(_) => {
                        st.nested_unsafe = true;
                    }
                }
            }
            Some(())
        };

    for idx in active {
        let lookup = lookups.get(usize::from(idx)).ok()?;
        let flag = lookup.lookup_flag();
        let skips = flag.contains(LookupFlag::IGNORE_BASE_GLYPHS)
            || flag.contains(LookupFlag::IGNORE_LIGATURES);
        if skips {
            st.any_skip_non_marks = true;
        }
        match lookup.subtables().ok()? {
            PositionSubtables::EmptyExtension | PositionSubtables::Single(_) => {}
            PositionSubtables::Pair(subs) => {
                if skips {
                    for sub in subs.iter() {
                        let cov = match sub.ok()? {
                            PairPos::Format1(f1) => f1.coverage().ok()?,
                            PairPos::Format2(f2) => f2.coverage().ok()?,
                        };
                        st.eligible &= !covered_mask(&sets, &cov, st.eligible);
                    }
                    continue;
                }
                let deltas = st
                    .pair_deltas
                    .get_or_insert_with(|| vec![0_i32; ASCII_COUNT * ASCII_COUNT]);
                let mut matched = vec![0_u128; TOTAL_SLOTS];
                for sub in subs.iter() {
                    audit_pair_subtable(
                        sub.ok()?,
                        has_nonzero_coords,
                        slot_gid,
                        &empty_ctx,
                        &mut matched,
                        &mut st.eligible,
                        deltas,
                    )?;
                }
            }
            PositionSubtables::Cursive(subs) => {
                for sub in subs.iter() {
                    st.eligible &= !covered_mask(&sets, &sub.ok()?.coverage().ok()?, st.eligible);
                }
            }
            PositionSubtables::MarkToBase(subs) => {
                for sub in subs.iter() {
                    st.eligible &=
                        !covered_mask(&sets, &sub.ok()?.mark_coverage().ok()?, st.eligible);
                }
            }
            PositionSubtables::MarkToLig(subs) => {
                for sub in subs.iter() {
                    st.eligible &=
                        !covered_mask(&sets, &sub.ok()?.mark_coverage().ok()?, st.eligible);
                }
            }
            PositionSubtables::MarkToMark(subs) => {
                for sub in subs.iter() {
                    st.eligible &=
                        !covered_mask(&sets, &sub.ok()?.mark1_coverage().ok()?, st.eligible);
                }
            }
            PositionSubtables::Contextual(subs) => {
                for sub in subs.iter() {
                    audit_seq(&sub.ok()?, &sets, skips, &mut audit_nested_gpos, st)?;
                }
            }
            PositionSubtables::ChainContextual(subs) => {
                for sub in subs.iter() {
                    audit_chained(&sub.ok()?, &sets, skips, &mut audit_nested_gpos, st)?;
                }
            }
        }
    }
    Some((dflt.has_optional_kern, has_any_kern))
}

fn audit_pair_subtable(
    sub: PairPos<'_>,
    has_nonzero_coords: bool,
    slot_gid: &[GlyphId16; TOTAL_SLOTS],
    empty_ctx: &ValueContext<'_>,
    matched: &mut [u128],
    eligible: &mut u128,
    deltas: &mut [i32],
) -> Option<()> {
    match sub {
        PairPos::Format1(f1) => {
            let cov = f1.coverage().ok()?;
            let bad = !f1.value_format2().is_empty()
                || (has_nonzero_coords
                    && f1
                        .value_format1()
                        .intersects(ValueFormat::ANY_DEVICE_OR_VARIDX));
            let (pair_sets, data) = (f1.pair_sets(), f1.offset_data());
            for (s1, &g1) in slot_gid.iter().enumerate() {
                let b1 = slot_to_byte(s1);
                if !has_byte(*eligible, b1) {
                    continue;
                }
                let Some(ci) = cov.get(g1) else { continue };
                if bad {
                    *eligible &= !(1_u128 << b1);
                    continue;
                }
                for rec in pair_sets
                    .get(usize::from(ci))
                    .ok()?
                    .pair_value_records()
                    .iter()
                {
                    let rec = rec.ok()?;
                    let g2 = rec.second_glyph();
                    let mut drop_b1 = false;
                    for (s2, &sg2) in slot_gid.iter().enumerate() {
                        let b2 = slot_to_byte(s2);
                        if sg2 != g2 || !has_byte(*eligible, b2) || has_byte(matched[s1], b2) {
                            continue;
                        }
                        matched[s1] |= 1_u128 << b2;
                        let val1 = rec.value_record1().value(data, empty_ctx).ok()?;
                        if record_pair(s1, s2, val1, eligible, deltas) {
                            drop_b1 = true;
                            break;
                        }
                    }
                    if drop_b1 {
                        *eligible &= !(1_u128 << b1);
                        break;
                    }
                }
            }
        }
        PairPos::Format2(f2) => {
            let cov = f2.coverage().ok()?;
            let bad = !f2.value_format2().is_empty()
                || (has_nonzero_coords
                    && f2
                        .value_format1()
                        .intersects(ValueFormat::ANY_DEVICE_OR_VARIDX));
            let (cd1, cd2) = (f2.class_def1().ok()?, f2.class_def2().ok()?);
            let (c1_count, c2_count) = (f2.class1_count(), f2.class2_count());
            let mut slot_c2 = [0_u16; TOTAL_SLOTS];
            for (s, &g) in slot_gid.iter().enumerate() {
                slot_c2[s] = cd2.get(g);
            }
            for (s1, &g1) in slot_gid.iter().enumerate() {
                let b1 = slot_to_byte(s1);
                if !has_byte(*eligible, b1) || cov.get(g1).is_none() {
                    continue;
                }
                if bad {
                    *eligible &= !(1_u128 << b1);
                    continue;
                }
                let c1 = cd1.get(g1);
                if c1 >= c1_count {
                    return None;
                }
                for (s2, &c2) in slot_c2.iter().enumerate() {
                    let b2 = slot_to_byte(s2);
                    if !has_byte(*eligible, b2) || has_byte(matched[s1], b2) {
                        continue;
                    }
                    matched[s1] |= 1_u128 << b2;
                    if c2 >= c2_count {
                        return None;
                    }
                    let [val1, _] = f2.values(c1, c2, empty_ctx).ok()?;
                    if record_pair(s1, s2, val1, eligible, deltas) {
                        *eligible &= !(1_u128 << b1);
                        break;
                    }
                }
            }
        }
    }
    Some(())
}
