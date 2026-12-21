//! Fail-closed lookup table, UTF-8 decoding, and contextual-rule matching for common UI
//! punctuation admitted alongside plain ASCII in [`super::AsciiShapeTable`].
//!
//! Each admitted scalar maps to a virtual 1-byte token in `0x10..=0x1D` (disjoint from
//! `ALL_AUDITED_MASK`: `0x20..=0x7E`, `\r`, `\n`, and `\t`) so the shared `u128` presence masks
//! and [`super::context::ContextRule`] representation cover printable ASCII, UI punctuation (`0..10`), and
//! inline-code/isolate formatting scalars (`10..14`) without widening or disturbing the pure-ASCII
//! fast path or changing analyzer/line-break classification for `UI_PUNCT_COUNT` (`0..10`).

#![forbid(unsafe_code)]

mod audit;
mod cache;
mod ctx;
#[cfg(test)]
mod ext_tests;
mod gpos;
mod probe;
#[cfg(test)]
mod zero_copy_tests;

use rune_font::audit::{Gpos, Gsub};
use rune_font::{Feature, FontRef, GlyphId, Language, ShapePlan, Shaper, UnicodeBuffer};

use self::audit::PunctAudit;
pub(super) use self::cache::PunctAuditCache;
#[cfg(test)]
pub(super) use self::cache::audit_gpos_for_test;
use self::cache::{audit_gpos_cached, audit_gsub_cached};
#[cfg(test)]
pub(super) use self::ctx::can_shape_with_punct;
pub(super) use self::ctx::can_shape_with_punct_in_context;
use self::ctx::{
    ActiveAsciiCtx, PunctContextRuleSet, SMALL_WIN_CAP, pair_falls_back, pair_falls_back_ascii,
    pair_falls_back_punct,
};
use self::gpos::{PairState, audit_legacy_kern_punct};
use self::probe::probe_punct;
use super::audit::GposVar;
use super::context::{
    ContextRuleSet, MAX_CTX_BACK, MAX_CTX_LOOK, MAX_CTX_REST, gpos_has_contextual,
};
use super::face_cache::FaceAuditCache;
use super::index::SlotReach;
use super::{
    ALL_AUDITED_MASK, ASCII_BIT_LUT, ASCII_COUNT, ASCII_END, ASCII_START, AsciiShapeTable,
    PRINTABLE_MASK, TOTAL_SLOTS, has_byte, round_f32_to_i32, slot_to_byte,
};

/// Prefix of [`PUNCT_CHARS`] admitted by the plain-ASCII layout fast path (`0..10`). Slots
/// `10..PUNCT_COUNT` are also handled by the shaper and `Analyzer`'s extended fast path while
/// `Analysis::is_plain_ascii_or_ui_punct` and `TextScanFlags::is_ascii_or_ui_punct` stay `0..10`.
pub(crate) const UI_PUNCT_COUNT: usize = 10;
/// Total number of scalars eligible for the extended ASCII shaping fast path (`0x10..=0x1D`).
pub(super) const PUNCT_COUNT: usize = 14;
/// Base virtual token byte inside `u128` masks (`0x10..=0x1D`), disjoint from `ALL_AUDITED_MASK`.
pub(in crate::engine) const PUNCT_BIT_BASE: u8 = 0x10;
/// Low-14-bit mask covering every [`PUNCT_CHARS`] slot.
pub(super) const PUNCT_ALL_MASK: u16 = (1_u16 << PUNCT_COUNT) - 1;
/// Slot mask for default-ignorable zero-width format controls (`U+200B`, `U+2066`, `U+2069`).
pub(super) const DEFAULT_IGNORABLE_PUNCT_MASK: u16 = (1 << 11) | (1 << 12) | (1 << 13);
/// `u128` mask covering every virtual punctuation token (`0x10..=0x1D`).
pub(crate) const PUNCT_VIRTUAL_MASK: u128 = (PUNCT_ALL_MASK as u128) << PUNCT_BIT_BASE;
pub(super) const ALL_AUDITED_AND_PUNCT_MASK: u128 = ALL_AUDITED_MASK | PUNCT_VIRTUAL_MASK;
pub(super) const PRINTABLE_AND_PUNCT_MASK: u128 = PRINTABLE_MASK | PUNCT_VIRTUAL_MASK;
const COMBINED_ROWS: usize = ASCII_COUNT + PUNCT_COUNT;

/// Ordered table of admitted UI punctuation and shaper-only space/isolate scalars (`0..PUNCT_COUNT`).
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
    '\u{202F}', // 10: NNBSP (E2 80 AF) — spacing, not default-ignorable
    '\u{200B}', // 11: ZWSP  (E2 80 8B) — default-ignorable, zero-width format control
    '\u{2066}', // 12: LRI   (E2 81 A6) — default-ignorable, zero-width format control, isolate +1
    '\u{2069}', // 13: PDI   (E2 81 A9) — default-ignorable, zero-width format control, isolate -1
];

const _: () = assert!(UI_PUNCT_COUNT <= PUNCT_COUNT);
const _: () = assert!((ALL_AUDITED_MASK & PUNCT_VIRTUAL_MASK) == 0);
const _: () = assert!((PUNCT_VIRTUAL_MASK & (1_u128 << b'\t')) == 0);
const _: () = assert!((PUNCT_BIT_BASE as usize) + PUNCT_COUNT <= ASCII_START as usize);

/// Returns `true` for zero-width default-ignorable format-control slots (`U+200B`, `U+2066`, `U+2069`).
#[inline]
pub(crate) const fn is_format_ignorable_punct(slot: usize) -> bool {
    slot < PUNCT_COUNT && ((DEFAULT_IGNORABLE_PUNCT_MASK >> slot) & 1) != 0
}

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

/// Decodes any admitted shaping punctuation or space/isolate UTF-8 sequence (`0..PUNCT_COUNT`)
/// starting at `bytes[i]`, returning `(slot, utf8_len)`.
#[inline]
pub(crate) const fn decode_punct_at(bytes: &[u8], i: usize) -> Option<(usize, usize)> {
    if i >= bytes.len() {
        return None;
    }
    match bytes.split_at(i).1 {
        [0xE2, 0x80, b2, ..] => match *b2 {
            0xAF => Some((10, 3)),
            0x8B => Some((11, 3)),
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
        [0xE2, 0x81, b2, ..] => match *b2 {
            0xA6 => Some((12, 3)),
            0xA9 => Some((13, 3)),
            _ => None,
        },
        [0xC2, 0xB7, ..] => Some((0, 2)),
        [0xC3, 0x97, ..] => Some((2, 2)),
        _ => None,
    }
}

#[inline(always)]
fn scan_ascii_punct_with(
    bytes: &[u8],
    decode: impl Fn(&[u8], usize) -> Option<(usize, usize)>,
) -> Option<u128> {
    let mut all = 0_u128;
    let mut i = 0;
    let len = bytes.len();
    while i < len {
        if bytes[i] < 0x80 {
            let mut ascii = 0_u128;
            while i + 4 <= len {
                let (b0, b1, b2, b3) = (bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]);
                if (b0 | b1 | b2 | b3) >= 0x80 {
                    break;
                }
                ascii |= ASCII_BIT_LUT[usize::from(b0)] | ASCII_BIT_LUT[usize::from(b1)]
                    | ASCII_BIT_LUT[usize::from(b2)] | ASCII_BIT_LUT[usize::from(b3)];
                i += 4;
            }
            while i < len && bytes[i] < 0x80 {
                ascii |= ASCII_BIT_LUT[usize::from(bytes[i])];
                i += 1;
            }
            if (ascii & !ALL_AUDITED_MASK) != 0 {
                return None;
            }
            all |= ascii;
        } else if let Some((slot, nlen)) = decode(bytes, i) {
            all |= 1_u128 << (PUNCT_BIT_BASE + slot as u8);
            i += nlen;
        } else {
            return None;
        }
    }
    Some(all)
}

/// Scans `bytes` in one pass for plain ASCII (`0x20..=0x7E`, `\r`, `\n`) plus analyzer-safe UI
/// punctuation (`0..UI_PUNCT_COUNT`), returning virtual bits `0x10..=0x19` or `None`.
#[inline]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn scan_plain_ascii_or_ui_punct(bytes: &[u8]) -> Option<u128> {
    scan_ascii_punct_with(bytes, decode_ui_punct_at)
}

/// Scans `bytes` in one pass for plain ASCII plus all admitted scalars (`0..PUNCT_COUNT`),
/// returning virtual bits `0x10..=0x1D` or `None`.
#[inline]
pub(crate) fn scan_plain_ascii_or_punct(bytes: &[u8]) -> Option<u128> {
    scan_ascii_punct_with(bytes, decode_punct_at)
}

const MAX_CTX_FWD: usize = MAX_CTX_REST + MAX_CTX_LOOK;
const _: () = assert!(2 * MAX_CTX_BACK + 2 * MAX_CTX_FWD - 1 <= SMALL_WIN_CAP);

#[inline]
fn ascii_ctx_hit(
    (ctx, active, in0): (&ContextRuleSet, u64, u128),
    bytes: &[u8],
    mut anchors: std::ops::Range<usize>,
    ignore: std::ops::Range<usize>,
) -> bool {
    anchors.any(|i| {
        let t = bytes[i];
        t >= ASCII_START
            && has_byte(in0, t)
            && ctx.matches_any_in_bounds(bytes, i, active, ignore.clone())
    })
}

#[inline]
fn seam_ctx_hit(
    ac: (&ContextRuleSet, u64, u128),
    left: &[u8],
    right: &[u8],
    anchors: std::ops::Range<usize>,
    ignore: std::ops::Range<usize>,
) -> bool {
    let (mut win, total) = ([0_u8; SMALL_WIN_CAP], left.len() + right.len());
    win[..left.len()].copy_from_slice(left);
    win[left.len()..total].copy_from_slice(right);
    ascii_ctx_hit(ac, &win[..total], anchors, ignore)
}

#[inline]
fn ascii_sub_ctx_hit(
    ac: (&ContextRuleSet, u64, u128),
    pre: &[u8],
    sub: &[u8],
    post: &[u8],
    at_start: bool,
    at_end: bool,
) -> bool {
    let is_ascii =
        |&&c: &&u8| (ASCII_START..=ASCII_END).contains(&c) || matches!(c, b'\r' | b'\n' | b'\t');
    let pt = if at_start { pre.iter().rev().take(MAX_CTX_BACK).take_while(is_ascii).count() } else { 0 };
    let qt = if at_end { post.iter().take(MAX_CTX_FWD).take_while(is_ascii).count() } else { 0 };
    if pt > 0 && qt > 0 && sub.len() < MAX_CTX_BACK + MAX_CTX_FWD {
        let (mut win, mid) = ([0_u8; SMALL_WIN_CAP], pt + sub.len());
        win[..pt].copy_from_slice(&pre[pre.len() - pt..]);
        win[pt..mid].copy_from_slice(sub);
        win[mid..mid + qt].copy_from_slice(&post[..qt]);
        return ascii_ctx_hit(ac, &win[..mid + qt], pt..mid, pt..mid);
    }
    let (mut cs, mut ce) = (0_usize, sub.len());
    if pt > 0 {
        let (st, lim) = (sub.len().min(MAX_CTX_BACK + MAX_CTX_FWD), sub.len().min(MAX_CTX_BACK));
        if seam_ctx_hit(ac, &pre[pre.len() - pt..], &sub[..st], pt..pt + lim, pt..pt + st) { return true; }
        cs = lim;
    }
    if qt > 0 {
        let seam = sub.len().saturating_sub(MAX_CTX_FWD);
        let copy = seam.saturating_sub(MAX_CTX_BACK);
        let st = sub.len() - copy;
        if seam_ctx_hit(ac, &sub[copy..], &post[..qt], seam - copy..st, 0..st) { return true; }
        ce = seam;
    }
    cs < ce && ascii_ctx_hit(ac, sub, cs..ce, 0..sub.len())
}

/// Zero-copy fast path for `ctx::check_punct_run` when no punctuation contextual rules are active
/// and contextual `GPOS` cannot bridge hidden ignorables.
#[allow(clippy::too_many_arguments)]
fn check_punct_run_zero_copy(
    table: &AsciiShapeTable,
    punct: &UiPunctTable,
    pre: &[u8],
    run: &[u8],
    post: &[u8],
    used_mask: u128,
    pre_mask: u128,
    post_mask: u128,
    hidden_mask: u128,
    has_ascii_pair: bool,
    has_punct_pair: bool,
    ascii_ctx: ActiveAsciiCtx<'_>,
) -> bool {
    if has_punct_pair
        && (((pre_mask & PUNCT_VIRTUAL_MASK) != 0 && pre.windows(2).any(|w| pair_falls_back_punct(punct, w[0], w[1])))
            || ((post_mask & PUNCT_VIRTUAL_MASK) != 0 && post.windows(2).any(|w| pair_falls_back_punct(punct, w[0], w[1]))))
    {
        return false;
    }
    let (has_hidden, len) = ((used_mask & hidden_mask) != 0, run.len());
    let (bridge_ascii, bridge_any) = (has_ascii_pair && has_hidden, (has_ascii_pair || has_punct_pair) && has_hidden);
    let only_hidden = (used_mask & PUNCT_VIRTUAL_MASK & !hidden_mask) == 0;
    let (mut prev, mut i) = (None::<(usize, u8)>, 0_usize);
    let (mut prev_tok, mut prev_vis, mut saw_hidden) = (pre.last().copied(), None::<u8>, false);
    while i < len {
        if has_punct_pair {
            while i < len && run[i] >= 0x80 {
                let Some((slot, n)) = decode_punct_at(run, i) else { return false; };
                let tok = punct_tok(slot);
                if prev_tok.is_some_and(|p| pair_falls_back_punct(punct, p, tok)) { return false; }
                prev_tok = Some(tok);
                if bridge_any {
                    if has_byte(hidden_mask, tok) {
                        saw_hidden = true;
                    } else {
                        if saw_hidden && prev_vis.is_some_and(|p| pair_falls_back_punct(punct, p, tok)) { return false; }
                        (prev_vis, saw_hidden) = (Some(tok), false);
                    }
                }
                i += n;
            }
        } else {
            while i < len && run[i] >= 0x80 { i += 1; }
        }
        if i >= len { break; }
        let a = i;
        while i < len && run[i] < 0x80 { i += 1; }
        let sub = &run[a..i];
        if has_punct_pair {
            if prev_tok.is_some_and(|p| pair_falls_back_punct(punct, p, sub[0]))
                || (bridge_any && saw_hidden && prev_vis.is_some_and(|p| pair_falls_back(table, punct, p, sub[0], has_ascii_pair, true)))
            {
                return false;
            }
            let last = sub[sub.len() - 1];
            (prev_tok, prev_vis, saw_hidden) = (Some(last), Some(last), false);
        } else if bridge_ascii && let Some((mut g, pb)) = prev && pair_falls_back_ascii(table, pb, sub[0]) {
            if only_hidden { return false; }
            let mut all = true;
            while g < a {
                let Some((slot, n)) = decode_punct_at(run, g) else { return false; };
                if !has_byte(hidden_mask, punct_tok(slot)) { all = false; break; }
                g += n;
            }
            if all { return false; }
        }
        if has_ascii_pair
            && ((a == 0 && pre.last().is_some_and(|&p| pair_falls_back_ascii(table, p, sub[0])))
                || sub.windows(2).any(|w| pair_falls_back_ascii(table, w[0], w[1]))
                || (i == len && post.first().is_some_and(|&q| pair_falls_back_ascii(table, sub[sub.len() - 1], q))))
        {
            return false;
        }
        if let Some(ac) = ascii_ctx && ascii_sub_ctx_hit(ac, pre, sub, post, a == 0, i == len) {
            return false;
        }
        prev = Some((i, sub[sub.len() - 1]));
    }
    if has_punct_pair && let (Some(p), Some(&q)) = (prev_tok, post.first()) && pair_falls_back_punct(punct, p, q) {
        return false;
    }
    true
}

/// Scans a shaping run with the pure-ASCII scanner when `is_ascii_len` is `true`, or the extended
/// punctuation and inline-code isolate scanner when `allow_punct` is `true`.
#[inline]
pub(crate) fn scan_run_ascii(bytes: &[u8], is_ascii_len: bool, allow_punct: bool) -> Option<u128> {
    if is_ascii_len {
        super::scan_plain_ascii(bytes)
    } else if allow_punct {
        scan_plain_ascii_or_punct(bytes)
    } else {
        None
    }
}

/// Verified per-`ShapePlan` side table for [`PUNCT_CHARS`] attached to [`AsciiShapeTable`].
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
pub(in crate::engine) struct UiPunctTable {
    #[cfg(test)]
    pub(super) eligible_mask: u16,
    #[cfg(not(test))]
    eligible_mask: u16,
    hidden_ignorable_mask: u16,
    outer_ctx_eligible_mask: u16,
    has_contextual_gpos: bool,
    ctx_unsafe_mask: u128,
    edge_unsafe_mask: u128,
    pair_first_mask: u128,
    pair_second_mask: u128,
    pair_adj_punct: [u128; PUNCT_COUNT],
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
    pub(in crate::engine) const fn hidden_ignorable_mask(&self) -> u16 {
        self.hidden_ignorable_mask
    }

    #[inline]
    pub(super) const fn hidden_ignorable_u128(&self) -> u128 {
        (self.hidden_ignorable_mask as u128) << PUNCT_BIT_BASE
    }

    #[inline]
    pub(super) const fn outer_ctx_eligible_u128(&self) -> u128 {
        (self.outer_ctx_eligible_mask as u128) << PUNCT_BIT_BASE
    }

    #[inline]
    pub(in crate::engine) const fn glyph_id(&self, slot: usize) -> u16 {
        self.glyph_id[slot]
    }

    #[inline]
    pub(in crate::engine) const fn base_x_advance(&self, slot: usize) -> i32 {
        self.base_x_advance[slot]
    }

    #[inline]
    pub(in crate::engine) const fn has_kerning_for(&self, used_mask: u128) -> bool {
        (used_mask & self.kern_first_mask) != 0 && (used_mask & self.kern_second_mask) != 0
    }

    #[inline]
    pub(in crate::engine) fn pair_delta(&self, t1: u8, t2: u8) -> i32 {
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

#[derive(Clone, Copy)]
pub(super) enum AsciiReach<'a> {
    Slices(&'a [SlotReach]),
    Flat {
        offsets: &'a [u32; TOTAL_SLOTS + 1],
        gids: &'a [GlyphId],
    },
}

impl AsciiReach<'_> {
    #[inline]
    pub(super) fn slot(&self, slot: usize) -> &[GlyphId] {
        match *self {
            Self::Slices(v) => &v[slot],
            Self::Flat { offsets, gids } => {
                &gids[offsets[slot] as usize..offsets[slot + 1] as usize]
            }
        }
    }
}

pub(super) struct AsciiAuditView<'a> {
    pub gsub_active: &'a [u16],
    pub gpos_active: &'a [u16],
    pub has_legacy_kern_active: bool,
    pub gpos_has_alt_rvrn: bool,
    pub has_gdef: bool,
    pub eligible: u128,
    pub slot_gid: &'a [GlyphId; TOTAL_SLOTS],
    pub base_x_advance: &'a [i32; ASCII_COUNT],
    pub reachable: AsciiReach<'a>,
}

/// Compact ASCII audit state retained until the first UI-punctuation run triggers [`build`].
pub(crate) struct PunctSeed {
    pub(super) gsub_active: Box<[u16]>,
    pub(super) gpos_active: Box<[u16]>,
    pub(super) has_legacy_kern_active: bool,
    pub(super) gpos_has_alt_rvrn: bool,
    pub(super) slot_gid: [GlyphId; TOTAL_SLOTS],
    reachable_offsets: [u32; TOTAL_SLOTS + 1],
    reachable_gids: Box<[GlyphId]>,
}

impl PunctSeed {
    pub(super) fn from_parts(
        gsub_active: Vec<u16>,
        gpos_active: Vec<u16>,
        has_legacy_kern_active: bool,
        gpos_has_alt_rvrn: bool,
        slot_gid: [GlyphId; TOTAL_SLOTS],
        reachable: &[SlotReach],
    ) -> Self {
        let total: usize = reachable.iter().map(SlotReach::len).sum();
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
            gpos_has_alt_rvrn,
            slot_gid,
            reachable_offsets: offsets,
            reachable_gids: gids.into_boxed_slice(),
        }
    }

    #[inline]
    pub(super) fn as_reach(&self) -> AsciiReach<'_> {
        AsciiReach::Flat {
            offsets: &self.reachable_offsets,
            gids: &self.reachable_gids,
        }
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
    font_index: u32,
    harf_shaper: &Shaper<'_>,
    shaper_plan: &ShapePlan,
    language: Option<&Language>,
    features: &[Feature],
    gsub: Option<&Gsub<'_>>,
    gpos: Option<&Gpos<'_>>,
    gpos_var: GposVar<'_>,
    ascii: &AsciiAuditView<'_>,
    is_mark: &impl Fn(GlyphId) -> bool,
    audit_cache: Option<(u64, &mut FaceAuditCache)>,
    buffer: &mut UnicodeBuffer,
) -> Option<Box<UiPunctTable>> {
    let no_feat_vars = !gsub.is_some_and(Gsub::has_feature_variations)
        && !gpos.is_some_and(Gpos::has_feature_variations);
    let mut audit_cache = audit_cache.filter(|_| no_feat_vars);
    let probed = probe_punct(
        font,
        font_index,
        harf_shaper,
        shaper_plan,
        language,
        features,
        gsub,
        gpos,
        gpos_var.has_nonzero_coords,
        ascii,
        is_mark,
        audit_cache.as_mut().map(|(id, c)| (*id, &mut **c)),
        buffer,
    )?;
    let (glyph_id, base_x_advance) = (probed.glyph_id, probed.base_x_advance);

    let mut st = PunctAudit::new(ascii.eligible, probed.punct_eligible);
    if let Some(gsub) = gsub {
        audit_gsub_cached(
            gsub,
            font_index,
            ascii,
            &probed,
            is_mark,
            audit_cache.as_mut().map(|(id, c)| (*id, &mut **c)),
            &mut st,
        )?;
        if st.punct_eligible == 0 {
            return None;
        }
    }
    let mut hidden = probed.hidden_ignorable_mask & st.punct_eligible;
    if hidden != 0
        && let Some(gpos) = gpos
    {
        hidden = ctx::drop_covered_hidden_ignorables(
            gpos,
            ascii.gpos_active,
            &probed.cmap_gids,
            hidden,
        )?;
    }
    st.punct_eligible &= !probed.hidden_ignorable_mask;
    if st.punct_eligible == 0 && hidden == 0 {
        return None;
    }
    let mut all_gids = [GlyphId::NOTDEF; TOTAL_SLOTS + PUNCT_COUNT];
    all_gids[..TOTAL_SLOTS].copy_from_slice(ascii.slot_gid);
    all_gids[TOTAL_SLOTS..].copy_from_slice(&probed.punct_gid);
    for p in 0..PUNCT_COUNT {
        if (probed.hidden_ignorable_mask & (1_u16 << p)) != 0 {
            all_gids[TOTAL_SLOTS + p] = GlyphId::NOTDEF;
        }
    }
    let pair_state = if let Some(gpos) = gpos {
        if st.punct_eligible == 0 {
            let _ = gpos.lookup_list().ok()?;
            None
        } else {
            audit_gpos_cached(
                gpos,
                font_index,
                gpos_var,
                &all_gids,
                ascii,
                &base_x_advance,
                audit_cache,
                hidden != 0,
                &mut st,
            )?
        }
    } else {
        None
    };
    if st.punct_eligible == 0 && hidden == 0 {
        return None;
    }
    if ascii.has_legacy_kern_active {
        audit_legacy_kern_punct(font, &all_gids, &mut st)?;
        if st.punct_eligible == 0 && hidden == 0 {
            return None;
        }
    }

    let (kern_first_mask, kern_second_mask, kern_offsets, kern_right, kern_delta) = build_kern_csr(
        pair_state.as_ref(),
        ascii.base_x_advance,
        &base_x_advance,
        &mut st,
    )?;
    st.punct_eligible |= hidden;
    if st.punct_eligible == 0 {
        return None;
    }
    let has_contextual_gpos = gpos_has_contextual(gpos, ascii.gpos_active);
    let outer_ctx_eligible_mask = if !has_contextual_gpos {
        st.punct_eligible
    } else {
        let mut mask = st.punct_eligible & !hidden & !st.multi_reach_mask;
        for p in 0..PUNCT_COUNT {
            if probed.cmap_gids[p] != probed.punct_gid[p] {
                mask &= !(1_u16 << p);
            }
        }
        mask
    };

    let elig_ap = st.eligible_ap();
    let (mut pair_first_mask, mut pair_second_mask) = (0_u128, 0_u128);
    let mut pair_adj_punct = [0_u128; PUNCT_COUNT];
    for s1 in 0..ASCII_COUNT {
        let b1 = ASCII_START + s1 as u8;
        let m = if has_byte(st.ascii_eligible, b1) { st.fallback_next_ascii[s1] & st.punct_eligible } else { 0 };
        st.fallback_next_ascii[s1] = m;
        if m != 0 {
            let bit = 1_u128 << b1;
            pair_first_mask |= bit;
            pair_second_mask |= (m as u128) << PUNCT_BIT_BASE;
            let mut rem = m;
            while rem != 0 { pair_adj_punct[rem.trailing_zeros() as usize] |= bit; rem &= rem - 1; }
        }
    }
    for p1 in 0..PUNCT_COUNT {
        let m = if st.has_punct(p1) { st.fallback_next_punct[p1] & elig_ap } else { 0 };
        st.fallback_next_punct[p1] = m;
        if m != 0 {
            pair_first_mask |= 1_u128 << punct_tok(p1);
            pair_second_mask |= m;
            pair_adj_punct[p1] |= m;
        }
    }
    let context_rules = PunctContextRuleSet::from_audited(st.context_rules, elig_ap);
    Some(Box::new(UiPunctTable {
        eligible_mask: st.punct_eligible,
        hidden_ignorable_mask: hidden,
        outer_ctx_eligible_mask,
        has_contextual_gpos,
        ctx_unsafe_mask: st.ctx_unsafe & elig_ap,
        edge_unsafe_mask: st.edge_unsafe & elig_ap,
        pair_first_mask,
        pair_second_mask,
        pair_adj_punct,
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
        // Emit virtual punctuation tokens (`0x10..=0x1D`) before ASCII (`0x20..=0x7E`) so each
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
