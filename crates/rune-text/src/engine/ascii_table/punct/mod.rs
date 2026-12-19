//! Fail-closed lookup table, UTF-8 decoding, and contextual-rule matching for common UI
//! punctuation admitted alongside plain ASCII in [`super::AsciiShapeTable`].
//!
//! Each admitted scalar maps to a virtual 1-byte token in `0x10..=0x19` (disjoint from
//! `ALL_AUDITED_MASK`: `0x20..=0x7E`, `\r`, `\n`, and `\t`) so the shared `u128` presence masks
//! and [`ContextRule`] representation cover both printable ASCII and UI punctuation without
//! widening or disturbing the pure-ASCII fast path. OpenType table auditing lives in
//! [`super::punct_audit`].

#![forbid(unsafe_code)]

mod audit;
mod gpos;

use rune_font::audit::{Gpos, Gsub};
use rune_font::{
    BufferClusterLevel, Direction, Feature, FontRef, GlyphId, Language, ShapeOptions, ShapePlan,
    Shaper, UnicodeBuffer, tags,
};

use self::audit::{PunctAudit, audit_gsub_punct};
use self::gpos::{PairState, audit_gpos_punct, audit_legacy_kern_punct};
use super::audit::GposVar;
use super::context::{
    ContextRule, MAX_CONTEXT_RULES, MAX_CTX_BACK, MAX_CTX_LOOK, MAX_CTX_REST, compute_adj_mask,
};
use super::{
    ALL_AUDITED_MASK, ASCII_COUNT, ASCII_END, ASCII_START, AsciiShapeTable, PRINTABLE_MASK,
    TOTAL_SLOTS, has_byte, round_f32_to_i32, slot_to_byte,
};

/// Number of common UI punctuation scalars eligible for the extended ASCII shaping fast path.
pub(super) const PUNCT_COUNT: usize = 10;
/// Base virtual token byte inside `u128` masks (`0x10..=0x19`), disjoint from `ALL_AUDITED_MASK`.
pub(super) const PUNCT_BIT_BASE: u8 = 0x10;
/// Low-10-bit mask covering every [`PUNCT_CHARS`] slot.
pub(super) const PUNCT_ALL_MASK: u16 = (1_u16 << PUNCT_COUNT) - 1;
/// `u128` mask covering every virtual UI punctuation token (`0x10..=0x19`).
pub(crate) const PUNCT_VIRTUAL_MASK: u128 = (PUNCT_ALL_MASK as u128) << PUNCT_BIT_BASE;
pub(super) const ALL_AUDITED_AND_PUNCT_MASK: u128 = ALL_AUDITED_MASK | PUNCT_VIRTUAL_MASK;
pub(super) const PRINTABLE_AND_PUNCT_MASK: u128 = PRINTABLE_MASK | PUNCT_VIRTUAL_MASK;
const COMBINED_ROWS: usize = ASCII_COUNT + PUNCT_COUNT;
const STACK_TOKEN_CAP: usize = 256;

/// Ordered table of admitted UI punctuation scalars (index = slot `0..PUNCT_COUNT`).
pub(crate) const PUNCT_CHARS: [char; PUNCT_COUNT] = [
    '\u{00B7}', // 0: · (C2 B7)
    '\u{2022}', // 1: • (E2 80 A2)
    '\u{00D7}', // 2: × (C3 97)
    '\u{2013}', // 3: – (E2 80 93)
    '\u{2014}', // 4: — (E2 80 94)
    '\u{2026}', // 5: … (E2 80 A6)
    '\u{2018}', // 6: ‘ (E2 80 98)
    '\u{2019}', // 7: ’ (E2 80 99)
    '\u{201C}', // 8: “ (E2 80 9C)
    '\u{201D}', // 9: ” (E2 80 9D)
];

const _: () = assert!((ALL_AUDITED_MASK & PUNCT_VIRTUAL_MASK) == 0);
const _: () = assert!((PUNCT_VIRTUAL_MASK & (1_u128 << b'\t')) == 0);
const _: () = assert!((PUNCT_BIT_BASE as usize) + PUNCT_COUNT <= ASCII_START as usize);

#[inline]
pub(crate) const fn punct_tok(slot: usize) -> u8 {
    PUNCT_BIT_BASE + slot as u8
}

#[inline]
pub(super) const fn tok_to_punct(tok: u8) -> Option<usize> {
    if tok >= PUNCT_BIT_BASE && tok < PUNCT_BIT_BASE + PUNCT_COUNT as u8 {
        Some((tok - PUNCT_BIT_BASE) as usize)
    } else {
        None
    }
}

#[inline]
pub(super) const fn all_slot_tok(slot: usize) -> u8 {
    if slot < TOTAL_SLOTS {
        slot_to_byte(slot)
    } else {
        punct_tok(slot - TOTAL_SLOTS)
    }
}

#[inline]
pub(crate) const fn scan_punct_bits(used_mask: u128) -> u16 {
    ((used_mask >> PUNCT_BIT_BASE) as u16) & PUNCT_ALL_MASK
}

/// Decodes one admitted UI punctuation UTF-8 sequence starting at `bytes[i]`, returning
/// `(slot, utf8_len)`.
#[inline]
pub(crate) const fn decode_ui_punct_at(bytes: &[u8], i: usize) -> Option<(usize, usize)> {
    let len = bytes.len();
    if i >= len {
        return None;
    }
    match bytes[i] {
        0xC2 if i + 1 < len && bytes[i + 1] == 0xB7 => Some((0, 2)),
        0xC3 if i + 1 < len && bytes[i + 1] == 0x97 => Some((2, 2)),
        0xE2 if i + 2 < len && bytes[i + 1] == 0x80 => match bytes[i + 2] {
            0x93 => Some((3, 3)),
            0x94 => Some((4, 3)),
            0x98 => Some((6, 3)),
            0x99 => Some((7, 3)),
            0x9C => Some((8, 3)),
            0x9D => Some((9, 3)),
            0xA2 => Some((1, 3)),
            0xA6 => Some((5, 3)),
            _ => None,
        },
        _ => None,
    }
}

/// Scans `bytes` in one pass for plain ASCII (`0x20..=0x7E`, `\r`, `\n`) plus [`PUNCT_CHARS`],
/// returning a `u128` presence mask (UI punctuation mapped to virtual bits `0x10..=0x19`) or
/// `None` if any byte or UTF-8 sequence falls outside that set.
#[inline]
pub(crate) fn scan_plain_ascii_or_ui_punct(bytes: &[u8]) -> Option<u128> {
    let mut all = 0_u128;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b < 0x80 {
            if matches!(b, ASCII_START..=ASCII_END | b'\r' | b'\n') {
                all |= 1_u128 << b;
                i += 1;
            } else {
                return None;
            }
        } else if let Some((slot, len)) = decode_ui_punct_at(bytes, i) {
            all |= 1_u128 << (PUNCT_BIT_BASE + slot as u8);
            i += len;
        } else {
            return None;
        }
    }
    Some(all)
}

/// Scans a shaping run with the pure-ASCII scanner when `is_ascii_len` is `true`, or the extended
/// UI punctuation scanner when `allow_punct` is `true`.
#[inline]
pub(crate) fn scan_run_ascii(bytes: &[u8], is_ascii_len: bool, allow_punct: bool) -> Option<u128> {
    if is_ascii_len {
        super::scan_plain_ascii(bytes)
    } else if allow_punct {
        scan_plain_ascii_or_ui_punct(bytes)
    } else {
        None
    }
}

#[inline]
fn tokenize_into(bytes: &[u8], dst: &mut [u8]) -> Option<usize> {
    let (mut i, mut out) = (0_usize, 0_usize);
    while i < bytes.len() {
        let b = bytes[i];
        if b < 0x80 {
            dst[out] = b;
            i += 1;
        } else {
            let (slot, len) = decode_ui_punct_at(bytes, i)?;
            dst[out] = punct_tok(slot);
            i += len;
        }
        out += 1;
    }
    Some(out)
}

struct PunctContextRuleSet {
    anchor_mask: u128,
    adj_union_mask: u128,
    rules: Box<[ContextRule]>,
}

impl PunctContextRuleSet {
    fn from_audited(raw: Vec<ContextRule>, eligible_ap: u128) -> Option<Box<Self>> {
        let printable_ap = eligible_ap & PRINTABLE_AND_PUNCT_MASK;
        let mut rules = Vec::with_capacity(raw.len().min(MAX_CONTEXT_RULES));
        let (mut anchor_mask, mut adj_union_mask) = (0_u128, 0_u128);
        'next_rule: for mut rule in raw {
            if rules.len() >= MAX_CONTEXT_RULES {
                break;
            }
            let (bl, rl, ll) = (
                usize::from(rule.back_len),
                usize::from(rule.rest_len),
                usize::from(rule.look_len),
            );
            rule.in0 &= printable_ap;
            if bl > MAX_CTX_BACK || rl > MAX_CTX_REST || ll > MAX_CTX_LOOK || rule.in0 == 0 {
                continue;
            }
            for (slice, used) in [
                (&mut rule.back[..], bl),
                (&mut rule.rest[..], rl),
                (&mut rule.look[..], ll),
            ] {
                for slot in &mut slice[..used] {
                    *slot &= eligible_ap;
                    if *slot == 0 {
                        continue 'next_rule;
                    }
                }
                slice[used..].fill(0);
            }
            rule.adj_mask = compute_adj_mask(
                rule.back_len,
                rule.rest_len,
                rule.look_len,
                &rule.back,
                &rule.rest,
                &rule.look,
            );
            anchor_mask |= rule.in0;
            adj_union_mask |= rule.adj_mask;
            rules.push(rule);
        }
        (!rules.is_empty()).then(|| {
            Box::new(Self {
                anchor_mask,
                adj_union_mask,
                rules: rules.into_boxed_slice(),
            })
        })
    }

    #[inline]
    fn active_for(&self, used_mask: u128) -> (u64, u128) {
        if (used_mask & self.anchor_mask) == 0 || (used_mask & self.adj_union_mask) == 0 {
            return (0, 0);
        }
        let (mut active, mut active_in0) = (0_u64, 0_u128);
        for (idx, rule) in self.rules.iter().enumerate() {
            if (used_mask & rule.in0) == 0 || (used_mask & rule.adj_mask) == 0 {
                continue;
            }
            let (bl, rl, ll) = (
                usize::from(rule.back_len),
                usize::from(rule.rest_len),
                usize::from(rule.look_len),
            );
            if rule.back[..bl].iter().all(|&m| (used_mask & m) != 0)
                && rule.rest[..rl].iter().all(|&m| (used_mask & m) != 0)
                && rule.look[..ll].iter().all(|&m| (used_mask & m) != 0)
            {
                active |= 1_u64 << idx;
                active_in0 |= rule.in0;
            }
        }
        (active, active_in0)
    }

    #[inline]
    fn matches_any_at(&self, toks: &[u8], i: usize, mut cand: u64) -> bool {
        let Some(&anchor) = toks.get(i) else {
            return false;
        };
        while cand != 0 {
            let rule = &self.rules[cand.trailing_zeros() as usize];
            if has_byte(rule.in0, anchor) && rule_matches_toks(rule, toks, i) {
                return true;
            }
            cand &= cand - 1;
        }
        false
    }

    #[inline]
    fn heap_bytes(&self) -> usize {
        std::mem::size_of::<Self>() + std::mem::size_of_val(&*self.rules)
    }
}

#[inline]
fn rule_matches_toks(rule: &ContextRule, toks: &[u8], i: usize) -> bool {
    let (bl, rl, ll) = (
        usize::from(rule.back_len),
        usize::from(rule.rest_len),
        usize::from(rule.look_len),
    );
    if i < bl || toks.len().saturating_sub(i) < 1 + rl + ll {
        return false;
    }
    (0..rl).all(|k| has_byte(rule.rest[k], toks[i + 1 + k]))
        && (0..bl).all(|k| has_byte(rule.back[k], toks[i - 1 - k]))
        && (0..ll).all(|k| has_byte(rule.look[k], toks[i + 1 + rl + k]))
}

/// Verified per-`ShapePlan` side table for [`PUNCT_CHARS`] attached to [`AsciiShapeTable`].
pub(super) struct UiPunctTable {
    #[cfg(test)]
    pub(super) eligible_mask: u16,
    #[cfg(not(test))]
    eligible_mask: u16,
    ctx_unsafe_mask: u128,
    edge_unsafe_mask: u128,
    pair_first_mask: u128,
    pair_second_mask: u128,
    fallback_next_ascii: [u16; ASCII_COUNT],
    fallback_next_punct: [u128; PUNCT_COUNT],
    context_rules: Option<Box<PunctContextRuleSet>>,
    kern_first_mask: u128,
    kern_second_mask: u128,
    glyph_id: [u16; PUNCT_COUNT],
    base_x_advance: [i32; PUNCT_COUNT],
    kern_offsets: [u16; COMBINED_ROWS + 1],
    kern_right: Box<[u8]>,
    kern_delta: Box<[i32]>,
}

impl UiPunctTable {
    #[inline]
    pub(super) const fn eligible_u128(&self) -> u128 {
        (self.eligible_mask as u128) << PUNCT_BIT_BASE
    }

    #[inline]
    pub(super) const fn glyph_id(&self, slot: usize) -> u16 {
        self.glyph_id[slot]
    }

    #[inline]
    pub(super) const fn base_x_advance(&self, slot: usize) -> i32 {
        self.base_x_advance[slot]
    }

    #[inline]
    pub(super) const fn has_kerning_for(&self, used_mask: u128) -> bool {
        (used_mask & self.kern_first_mask) != 0 && (used_mask & self.kern_second_mask) != 0
    }

    #[inline]
    pub(super) fn pair_delta(&self, t1: u8, t2: u8) -> i32 {
        if !has_byte(self.kern_first_mask, t1) || !has_byte(self.kern_second_mask, t2) {
            return 0;
        }
        let row = if t1 >= ASCII_START {
            usize::from(t1 - ASCII_START)
        } else if let Some(p1) = tok_to_punct(t1) {
            ASCII_COUNT + p1
        } else {
            return 0;
        };
        let (lo, hi) = (
            usize::from(self.kern_offsets[row]),
            usize::from(self.kern_offsets[row + 1]),
        );
        match self.kern_right[lo..hi].binary_search(&t2) {
            Ok(idx) => self.kern_delta[lo + idx],
            Err(_) => 0,
        }
    }

    pub(super) fn heap_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + std::mem::size_of_val(&*self.kern_right)
            + std::mem::size_of_val(&*self.kern_delta)
            + self
                .context_rules
                .as_deref()
                .map_or(0, PunctContextRuleSet::heap_bytes)
    }
}

/// Returns whether a UTF-8 slice containing plain ASCII plus at least one admitted UI punctuation
/// scalar can be shaped bit-for-bit identically to `rune-font` directly.
pub(super) fn can_shape_with_punct(
    table: &AsciiShapeTable,
    punct: &UiPunctTable,
    bytes: &[u8],
    used_mask: u128,
    text_is_ascii_or_ui_punct: bool,
    whole_text: bool,
) -> bool {
    let mut allowed = table.eligible_mask | punct.eligible_u128();
    if !text_is_ascii_or_ui_punct {
        allowed &= !(table.non_ascii_context_unsafe_mask | punct.ctx_unsafe_mask);
    }
    if !whole_text {
        allowed &= !(table.edge_context_unsafe_mask | punct.edge_unsafe_mask);
    }
    if (used_mask & !allowed) != 0 {
        return false;
    }
    let has_ascii_pair =
        (used_mask & table.pair_first_mask) != 0 && (used_mask & table.pair_second_mask) != 0;
    let has_punct_pair =
        (used_mask & punct.pair_first_mask) != 0 && (used_mask & punct.pair_second_mask) != 0;
    let ascii_ctx = table.context_rules.as_deref().and_then(|ctx| {
        let (active, in0) = ctx.active_for(used_mask & ALL_AUDITED_MASK);
        (active != 0).then_some((ctx, active, in0))
    });
    let punct_ctx = punct.context_rules.as_deref().and_then(|ctx| {
        let (active, in0) = ctx.active_for(used_mask);
        (active != 0).then_some((ctx, active, in0))
    });
    if !has_ascii_pair && !has_punct_pair && ascii_ctx.is_none() && punct_ctx.is_none() {
        return true;
    }
    let mut stack = [0_u8; STACK_TOKEN_CAP];
    let heap;
    let toks: &[u8] = if bytes.len() <= stack.len() {
        let Some(n) = tokenize_into(bytes, &mut stack) else {
            return false;
        };
        &stack[..n]
    } else {
        let mut buf = vec![0_u8; bytes.len()];
        let Some(n) = tokenize_into(bytes, &mut buf) else {
            return false;
        };
        heap = buf;
        &heap[..n]
    };
    if has_ascii_pair || has_punct_pair {
        for pair in toks.windows(2) {
            let (t0, t1) = (pair[0], pair[1]);
            if t0 >= ASCII_START {
                let s0 = usize::from(t0 - ASCII_START);
                if let Some(p1) = tok_to_punct(t1) {
                    if has_punct_pair && (punct.fallback_next_ascii[s0] & (1_u16 << p1)) != 0 {
                        return false;
                    }
                } else if has_ascii_pair && has_byte(table.fallback_next_mask[s0], t1) {
                    return false;
                }
            } else if let Some(p0) = tok_to_punct(t0)
                && has_punct_pair
                && has_byte(punct.fallback_next_punct[p0], t1)
            {
                return false;
            }
        }
    }
    if let Some((ctx, active, in0)) = ascii_ctx {
        for (i, &t) in toks.iter().enumerate() {
            if t >= ASCII_START && has_byte(in0, t) && ctx.matches_any_at(toks, i, active) {
                return false;
            }
        }
    }
    if let Some((ctx, active, in0)) = punct_ctx {
        for (i, &t) in toks.iter().enumerate() {
            if has_byte(in0, t) && ctx.matches_any_at(toks, i, active) {
                return false;
            }
        }
    }
    true
}

pub(super) struct AsciiAuditView<'a> {
    pub gsub_active: &'a [u16],
    pub gpos_active: &'a [u16],
    pub has_legacy_kern_active: bool,
    pub eligible: u128,
    pub slot_gid: &'a [GlyphId; TOTAL_SLOTS],
    pub base_x_advance: &'a [i32; ASCII_COUNT],
    pub reachable: &'a [Vec<GlyphId>],
}

/// Compact ASCII audit state retained until the first UI-punctuation run triggers [`build`].
pub(crate) struct PunctSeed {
    pub(super) gsub_active: Box<[u16]>,
    pub(super) gpos_active: Box<[u16]>,
    pub(super) has_legacy_kern_active: bool,
    pub(super) slot_gid: [GlyphId; TOTAL_SLOTS],
    reachable_offsets: [u32; TOTAL_SLOTS + 1],
    reachable_gids: Box<[GlyphId]>,
}

impl PunctSeed {
    pub(super) fn from_parts(
        gsub_active: Vec<u16>,
        gpos_active: Vec<u16>,
        has_legacy_kern_active: bool,
        slot_gid: [GlyphId; TOTAL_SLOTS],
        reachable: &[Vec<GlyphId>],
    ) -> Self {
        let total: usize = reachable.iter().map(Vec::len).sum();
        let mut offsets = [0_u32; TOTAL_SLOTS + 1];
        let mut gids = Vec::with_capacity(total);
        for (slot, list) in reachable.iter().enumerate().take(TOTAL_SLOTS) {
            offsets[slot] = gids.len() as u32;
            gids.extend_from_slice(list);
        }
        offsets[TOTAL_SLOTS] = gids.len() as u32;
        Self {
            gsub_active: gsub_active.into_boxed_slice(),
            gpos_active: gpos_active.into_boxed_slice(),
            has_legacy_kern_active,
            slot_gid,
            reachable_offsets: offsets,
            reachable_gids: gids.into_boxed_slice(),
        }
    }

    pub(super) fn unpack_reachable(&self) -> Vec<Vec<GlyphId>> {
        let mut out = Vec::with_capacity(TOTAL_SLOTS);
        for slot in 0..TOTAL_SLOTS {
            let lo = self.reachable_offsets[slot] as usize;
            let hi = self.reachable_offsets[slot + 1] as usize;
            out.push(self.reachable_gids[lo..hi].to_vec());
        }
        out
    }

    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + std::mem::size_of_val(&*self.gsub_active)
            + std::mem::size_of_val(&*self.gpos_active)
            + std::mem::size_of_val(&*self.reachable_gids)
    }
}

/// Probes [`PUNCT_CHARS`] through `rune-font` and audits `GSUB`, `GPOS`, and legacy `kern` tables
/// fail-closed against the already-audited ASCII slot set.
#[allow(clippy::too_many_arguments)]
pub(super) fn build(
    font: &FontRef<'_>,
    harf_shaper: &Shaper<'_>,
    shaper_plan: &ShapePlan,
    language: Option<&Language>,
    features: &[Feature],
    gsub: Option<&Gsub<'_>>,
    gpos: Option<&Gpos<'_>>,
    gpos_var: GposVar<'_>,
    ascii: &AsciiAuditView<'_>,
    is_mark: &impl Fn(GlyphId) -> bool,
    buffer: &mut UnicodeBuffer,
) -> Option<Box<UiPunctTable>> {
    let charmap = font.cmap().ok()?;
    let (mut glyph_id, mut base_x_advance) = ([0_u16; PUNCT_COUNT], [0_i32; PUNCT_COUNT]);
    let (mut punct_gid, mut punct_eligible) = ([GlyphId::NOTDEF; PUNCT_COUNT], 0_u16);
    let mut reach: Vec<Vec<GlyphId>> = Vec::with_capacity(TOTAL_SLOTS + PUNCT_COUNT);
    reach.extend(ascii.reachable.iter().cloned());

    for (p, &ch) in PUNCT_CHARS.iter().enumerate() {
        let mut slot_reach = Vec::new();
        let Some(cmap_gid) = charmap.map(ch) else {
            reach.push(slot_reach);
            continue;
        };
        if cmap_gid == GlyphId::NOTDEF || is_mark(cmap_gid) {
            reach.push(slot_reach);
            continue;
        }
        slot_reach.push(cmap_gid);
        let mut probe = std::mem::take(buffer);
        probe.clear();
        probe.set_cluster_level(BufferClusterLevel::MonotoneCharacters);
        probe.add(ch, 0);
        probe.set_direction(Direction::LeftToRight);
        probe.set_script(tags::LATN);
        if let Some(&lang) = language {
            probe.set_language(lang);
        }
        let gbuf = harf_shaper.shape(
            probe,
            ShapeOptions::new()
                .plan(Some(shaper_plan))
                .features(features),
        );
        let (infos, positions) = (gbuf.glyph_infos(), gbuf.glyph_positions());
        if infos.len() == 1
            && positions.len() == 1
            && let Ok(gid16) = u16::try_from(infos[0].glyph_id)
            && gid16 != 0
        {
            let (sg, pos) = (GlyphId::new(gid16), positions[0]);
            if pos.x_offset == 0 && pos.y_offset == 0 && pos.y_advance == 0 && !is_mark(sg) {
                punct_eligible |= 1_u16 << p;
                glyph_id[p] = gid16;
                base_x_advance[p] = pos.x_advance;
                punct_gid[p] = sg;
                if sg != cmap_gid {
                    slot_reach.push(sg);
                }
            }
        }
        *buffer = gbuf.clear();
        reach.push(slot_reach);
    }
    if punct_eligible == 0 {
        return None;
    }

    let mut st = PunctAudit::new(ascii.eligible, punct_eligible);
    if let Some(gsub) = gsub {
        audit_gsub_punct(gsub, ascii.gsub_active, is_mark, &mut reach, &mut st)?;
        if st.punct_eligible == 0 {
            return None;
        }
    }
    let mut all_gids = [GlyphId::NOTDEF; TOTAL_SLOTS + PUNCT_COUNT];
    all_gids[..TOTAL_SLOTS].copy_from_slice(ascii.slot_gid);
    all_gids[TOTAL_SLOTS..].copy_from_slice(&punct_gid);
    let pair_state = if let Some(gpos) = gpos {
        audit_gpos_punct(
            gpos,
            ascii.gpos_active,
            gpos_var,
            &all_gids,
            ascii.base_x_advance,
            &base_x_advance,
            &mut st,
        )?
    } else {
        None
    };
    if st.punct_eligible == 0 {
        return None;
    }
    if ascii.has_legacy_kern_active {
        audit_legacy_kern_punct(font, &all_gids, &mut st)?;
        if st.punct_eligible == 0 {
            return None;
        }
    }

    let (kern_first_mask, kern_second_mask, kern_offsets, kern_right, kern_delta) = build_kern_csr(
        pair_state.as_ref(),
        ascii.base_x_advance,
        &base_x_advance,
        &mut st,
    )?;
    if st.punct_eligible == 0 {
        return None;
    }

    let elig_ap = st.eligible_ap();
    let (mut pair_first_mask, mut pair_second_mask) = (0_u128, 0_u128);
    for s1 in 0..ASCII_COUNT {
        let b1 = ASCII_START + s1 as u8;
        let m = if has_byte(st.ascii_eligible, b1) {
            st.fallback_next_ascii[s1] & st.punct_eligible
        } else {
            0
        };
        st.fallback_next_ascii[s1] = m;
        if m != 0 {
            pair_first_mask |= 1_u128 << b1;
            pair_second_mask |= (m as u128) << PUNCT_BIT_BASE;
        }
    }
    for p1 in 0..PUNCT_COUNT {
        let m = if st.has_punct(p1) {
            st.fallback_next_punct[p1] & elig_ap
        } else {
            0
        };
        st.fallback_next_punct[p1] = m;
        if m != 0 {
            pair_first_mask |= 1_u128 << punct_tok(p1);
            pair_second_mask |= m;
        }
    }
    let context_rules = PunctContextRuleSet::from_audited(st.context_rules, elig_ap);
    Some(Box::new(UiPunctTable {
        eligible_mask: st.punct_eligible,
        ctx_unsafe_mask: st.ctx_unsafe & elig_ap,
        edge_unsafe_mask: st.edge_unsafe & elig_ap,
        pair_first_mask,
        pair_second_mask,
        fallback_next_ascii: st.fallback_next_ascii,
        fallback_next_punct: st.fallback_next_punct,
        context_rules,
        kern_first_mask,
        kern_second_mask,
        glyph_id,
        base_x_advance,
        kern_offsets,
        kern_right,
        kern_delta,
    }))
}

#[inline]
fn push_kern(
    first_mask: &mut u128,
    second_mask: &mut u128,
    right: &mut Vec<u8>,
    delta: &mut Vec<i32>,
    t1: u8,
    t2: u8,
    d: i32,
) {
    if d != 0 {
        *first_mask |= 1_u128 << t1;
        *second_mask |= 1_u128 << t2;
        right.push(t2);
        delta.push(d);
    }
}

type KernCsr = (u128, u128, [u16; COMBINED_ROWS + 1], Box<[u8]>, Box<[i32]>);

fn build_kern_csr(
    pair_state: Option<&PairState>,
    ascii_base: &[i32; ASCII_COUNT],
    punct_base: &[i32; PUNCT_COUNT],
    st: &mut PunctAudit,
) -> Option<KernCsr> {
    let mut offsets = [0_u16; COMBINED_ROWS + 1];
    let Some(ps) = pair_state else {
        return Some((0, 0, offsets, Box::default(), Box::default()));
    };
    let (mut first_mask, mut second_mask) = (0_u128, 0_u128);
    let (mut right, mut delta) = (Vec::new(), Vec::new());
    for a1 in 0..ASCII_COUNT {
        offsets[a1] = u16::try_from(right.len()).ok()?;
        let b1 = ASCII_START + a1 as u8;
        if !has_byte(st.ascii_eligible, b1) {
            continue;
        }
        for p2 in 0..PUNCT_COUNT {
            if !st.has_punct(p2) || (st.fallback_next_ascii[a1] & (1_u16 << p2)) != 0 {
                continue;
            }
            match round_f32_to_i32(ps.adv_ap[a1 * PUNCT_COUNT + p2]).checked_sub(ascii_base[a1]) {
                Some(d) => push_kern(
                    &mut first_mask,
                    &mut second_mask,
                    &mut right,
                    &mut delta,
                    b1,
                    punct_tok(p2),
                    d,
                ),
                None => st.fallback_next_ascii[a1] |= 1_u16 << p2,
            }
        }
    }
    for p1 in 0..PUNCT_COUNT {
        offsets[ASCII_COUNT + p1] = u16::try_from(right.len()).ok()?;
        if !st.has_punct(p1) {
            continue;
        }
        let t1 = punct_tok(p1);
        // Emit virtual punctuation tokens (`0x10..=0x19`) before ASCII (`0x20..=0x7E`) so each
        // CSR row stays strictly ascending for `binary_search`.
        for p2 in 0..PUNCT_COUNT {
            let t2 = punct_tok(p2);
            if !st.has_punct(p2) || has_byte(st.fallback_next_punct[p1], t2) {
                continue;
            }
            match round_f32_to_i32(ps.adv_pp[p1 * PUNCT_COUNT + p2]).checked_sub(punct_base[p1]) {
                Some(d) => push_kern(
                    &mut first_mask,
                    &mut second_mask,
                    &mut right,
                    &mut delta,
                    t1,
                    t2,
                    d,
                ),
                None => st.fallback_next_punct[p1] |= 1_u128 << t2,
            }
        }
        for a2 in 0..ASCII_COUNT {
            let b2 = ASCII_START + a2 as u8;
            if !has_byte(st.ascii_eligible, b2) || has_byte(st.fallback_next_punct[p1], b2) {
                continue;
            }
            match round_f32_to_i32(ps.adv_pa[p1 * ASCII_COUNT + a2]).checked_sub(punct_base[p1]) {
                Some(d) => push_kern(
                    &mut first_mask,
                    &mut second_mask,
                    &mut right,
                    &mut delta,
                    t1,
                    b2,
                    d,
                ),
                None => st.fallback_next_punct[p1] |= 1_u128 << b2,
            }
        }
    }
    offsets[COMBINED_ROWS] = u16::try_from(right.len()).ok()?;
    Some((
        first_mask,
        second_mask,
        offsets,
        right.into_boxed_slice(),
        delta.into_boxed_slice(),
    ))
}
