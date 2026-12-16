//! Iterative, zero-allocation Universal Shaping Engine (USE) syllable segmentation.
//!
//! Matches HarfBuzz `ot_shaper_use_machine.rl` (`harfrust` 0.15.0) longest-match + earliest-rule
//! semantics in `O(N)` time, ignoring `CGJ` and `ZWNJ` immediately preceding a Unicode mark,
//! and capping each syllable span at [`MAX_SYLLABLE_LEN`].

use crate::ot::complex::MAX_SYLLABLE_LEN;
use crate::ot::layout::GlyphInfo;

use super::table::cat;

/// USE syllable classification stored in the low 4 bits of `GlyphInfo::syllable`.
///
/// The upper 4 bits hold a 1-based rolling serial (`1..=15`) so adjacent syllables always receive
/// distinct non-zero byte IDs (matching HarfBuzz `found_syllable`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(super) enum SyllableType {
    /// Reserved variant matching HarfBuzz `SyllableType::IndependentCluster` (never emitted).
    #[allow(dead_code)]
    IndependentCluster = 0,
    ViramaTerminatedCluster = 1,
    SakotTerminatedCluster = 2,
    StandardCluster = 3,
    NumberJoinerTerminatedCluster = 4,
    NumeralCluster = 5,
    SymbolCluster = 6,
    HieroglyphCluster = 7,
    BrokenCluster = 8,
    NonCluster = 9,
}

/// Returns the exclusive end index of the syllable starting at `start`.
#[inline]
pub(super) fn next_syllable(glyphs: &[GlyphInfo], start: usize) -> usize {
    if start >= glyphs.len() {
        return glyphs.len();
    }
    let id = glyphs[start].syllable;
    let mut end = start + 1;
    while end < glyphs.len() && glyphs[end].syllable == id {
        end += 1;
    }
    end
}

/// Segments `glyphs` into USE syllables, storing `(serial << 4) | kind` in `GlyphInfo::syllable`.
///
/// Returns `true` when at least one [`SyllableType::BrokenCluster`] was emitted.
/// Requires `GlyphInfo::indic_cat` to hold raw USE categories (`table::raw_category`).
pub(super) fn find_syllables(glyphs: &mut [GlyphInfo]) -> bool {
    let n = glyphs.len();
    if n == 0 {
        return false;
    }
    // Precompute `included` into `indic_pos` in one reverse pass so arbitrarily long `CGJ` /
    // `ZWNJ + mark` runs never trigger quadratic lookahead.
    let mut next_is_mark = false;
    for g in glyphs.iter_mut().rev() {
        let c = g.indic_cat;
        let inc = if c == cat::CGJ {
            false
        } else if c == cat::ZWNJ {
            !next_is_mark
        } else {
            true
        };
        g.indic_pos = u8::from(inc);
        if c != cat::CGJ {
            next_is_mark = rune_unicode::general_category(g.codepoint).is_mark();
        }
    }

    let mut serial = 1u8;
    let mut has_broken = false;
    let mut no_hiero_before = 0usize;
    let mut pos = 0usize;
    while pos < n {
        let limit = pos.saturating_add(MAX_SYLLABLE_LEN).min(n);
        if glyphs[pos].indic_pos == 0 {
            // Cap leading and overflow excluded `CGJ`/`ZWNJ` runs at `MAX_SYLLABLE_LEN` as
            // non-zero `NonCluster` syllables so `ContextFilter` stays isolated during GSUB.
            let end = find_next_inc(glyphs, pos, limit);
            let tag = (serial << 4) | SyllableType::NonCluster as u8;
            for g in &mut glyphs[pos..end] {
                g.syllable = tag;
            }
            serial = next_serial(serial);
            pos = end;
            continue;
        }
        let next = find_next_inc(glyphs, pos + 1, limit);
        let cur = Cursor {
            glyphs,
            pos,
            next,
            limit,
        };
        let (end_pos, kind) = scan_syllable(cur, &mut no_hiero_before);
        if kind == SyllableType::BrokenCluster {
            has_broken = true;
        }
        let tag = (serial << 4) | kind as u8;
        for g in &mut glyphs[pos..end_pos] {
            g.syllable = tag;
        }
        serial = next_serial(serial);
        pos = end_pos;
    }
    has_broken
}

#[inline]
const fn next_serial(serial: u8) -> u8 {
    if serial == 15 { 1 } else { serial + 1 }
}

#[inline]
fn find_next_inc(glyphs: &[GlyphInfo], mut i: usize, limit: usize) -> usize {
    while i < limit && glyphs[i].indic_pos == 0 {
        i += 1;
    }
    i
}

#[derive(Clone, Copy)]
struct Cursor<'a> {
    glyphs: &'a [GlyphInfo],
    pos: usize,
    next: usize,
    limit: usize,
}

impl<'a> Cursor<'a> {
    #[inline]
    fn cat(self) -> Option<u8> {
        if self.pos < self.limit {
            Some(self.glyphs[self.pos].indic_cat)
        } else {
            None
        }
    }

    #[inline]
    fn next_cat(self) -> Option<u8> {
        if self.next < self.limit {
            Some(self.glyphs[self.next].indic_cat)
        } else {
            None
        }
    }

    #[inline]
    fn advance(&mut self) {
        self.pos = self.next;
        self.next = if self.pos < self.limit {
            find_next_inc(self.glyphs, self.pos + 1, self.limit)
        } else {
            self.limit
        };
    }

    #[inline]
    fn eat(&mut self, expected: u8) -> bool {
        if self.cat() == Some(expected) {
            self.advance();
            true
        } else {
            false
        }
    }

    #[inline]
    fn eat_while(&mut self, expected: u8) {
        while self.cat() == Some(expected) {
            self.advance();
        }
    }
}

#[inline]
fn opt_zwnj(mut cur: Cursor<'_>) -> Cursor<'_> {
    if cur.cat() == Some(cat::ZWNJ) {
        cur.advance();
    }
    cur
}

#[inline]
fn max_cursor<'a>(a: Cursor<'a>, b: Cursor<'a>) -> Cursor<'a> {
    if b.pos > a.pos { b } else { a }
}

#[inline]
const fn is_h(c: u8) -> bool {
    matches!(c, cat::H | cat::HVM | cat::IS | cat::SK)
}

#[derive(Clone, Copy)]
struct ComplexEnds<'a> {
    vir: Option<Cursor<'a>>,
    sak: Option<Cursor<'a>>,
    std: Cursor<'a>,
}

impl<'a> ComplexEnds<'a> {
    #[inline]
    fn longest(self, extra: Option<Cursor<'a>>) -> Cursor<'a> {
        let mut best = self.std;
        if let Some(v) = self.vir {
            best = max_cursor(best, v);
        }
        if let Some(s) = self.sak {
            best = max_cursor(best, s);
        }
        if let Some(e) = extra {
            best = max_cursor(best, e);
        }
        best
    }
}

fn consume_consonant_modifiers(cur: &mut Cursor<'_>) {
    cur.eat_while(cat::CM_ABV);
    cur.eat_while(cat::CM_BLW);
    loop {
        if cur.cat().is_some_and(is_h) && cur.next_cat() == Some(cat::B) {
            cur.advance();
            cur.advance();
        } else if !cur.eat(cat::SUB) {
            break;
        }
        cur.eat_while(cat::CM_ABV);
        cur.eat_while(cat::CM_BLW);
    }
}

fn complex_after_start(mut cur: Cursor<'_>) -> ComplexEnds<'_> {
    consume_consonant_modifiers(&mut cur);
    let vir = if matches!(cur.cat(), Some(cat::IS | cat::RK)) {
        let mut c = cur;
        c.advance();
        Some(c)
    } else {
        None
    };
    // medial_consonants = MPre? MAbv? MBlw? MPst?
    cur.eat(cat::M_PRE);
    cur.eat(cat::M_ABV);
    cur.eat(cat::M_BLW);
    cur.eat(cat::M_PST);
    // dependent_vowels = VPre* VAbv* VBlw* VPst* | H
    if !cur.eat(cat::H) {
        cur.eat_while(cat::V_PRE);
        cur.eat_while(cat::V_ABV);
        cur.eat_while(cat::V_BLW);
        cur.eat_while(cat::V_PST);
    }
    // vowel_modifiers = HVM? VMPre* VMAbv* VMBlw* VMPst*
    cur.eat(cat::HVM);
    cur.eat_while(cat::VM_PRE);
    cur.eat_while(cat::VM_ABV);
    cur.eat_while(cat::VM_BLW);
    cur.eat_while(cat::VM_PST);
    // (Sk B)*
    while cur.cat() == Some(cat::SK) && cur.next_cat() == Some(cat::B) {
        cur.advance();
        cur.advance();
    }
    let sak = if cur.cat() == Some(cat::SK) {
        let mut c = cur;
        c.advance();
        Some(c)
    } else {
        None
    };
    // final_consonants = FAbv* FBlw* FPst*
    cur.eat_while(cat::F_ABV);
    cur.eat_while(cat::F_BLW);
    cur.eat_while(cat::F_PST);
    // final_modifiers = FMAbv* FMBlw* | FMPst?
    if !cur.eat(cat::FM_PST) {
        cur.eat_while(cat::FM_ABV);
        cur.eat_while(cat::FM_BLW);
    }
    ComplexEnds { vir, sak, std: cur }
}

fn sym_tail(mut cur: Cursor<'_>) -> Option<Cursor<'_>> {
    if cur.eat(cat::SM_ABV) {
        cur.eat_while(cat::SM_ABV);
        cur.eat_while(cat::SM_BLW);
        Some(cur)
    } else if cur.eat(cat::SM_BLW) {
        cur.eat_while(cat::SM_BLW);
        Some(cur)
    } else {
        None
    }
}

fn num_tail(mut cur: Cursor<'_>) -> (Option<Cursor<'_>>, Option<Cursor<'_>>) {
    let start = cur.pos;
    while cur.cat() == Some(cat::HN) && cur.next_cat() == Some(cat::N) {
        cur.advance();
        cur.advance();
    }
    let njt = if cur.cat() == Some(cat::HN) {
        let mut c = cur;
        c.advance();
        Some(c)
    } else {
        None
    };
    let num = if cur.pos > start { Some(cur) } else { None };
    (njt, num)
}

fn hieroglyph_end<'a>(mut cur: Cursor<'a>, no_hiero_before: &mut usize) -> Option<Cursor<'a>> {
    cur.eat_while(cat::SB);
    if !cur.eat(cat::G) {
        if cur.pos < cur.limit || cur.pos == cur.glyphs.len() {
            *no_hiero_before = cur.pos;
        }
        return None;
    }
    cur.eat(cat::HR);
    cur.eat(cat::HM);
    cur.eat_while(cat::SE);
    while cur.eat(cat::J) {
        cur.eat_while(cat::SB);
        if cur.eat(cat::G) {
            cur.eat(cat::HR);
            cur.eat(cat::HM);
            cur.eat_while(cat::SE);
        }
    }
    Some(cur)
}

struct Best<'a> {
    start: usize,
    cur: Cursor<'a>,
    kind: SyllableType,
    prio: u8,
}

impl<'a> Best<'a> {
    fn consider(&mut self, cand: Cursor<'a>, kind: SyllableType, prio: u8) {
        if cand.pos > self.start
            && (cand.pos > self.cur.pos || (cand.pos == self.cur.pos && prio < self.prio))
        {
            self.cur = cand;
            self.kind = kind;
            self.prio = prio;
        }
    }

    fn consider_complex(&mut self, ce: ComplexEnds<'a>) {
        if let Some(v) = ce.vir {
            self.consider(opt_zwnj(v), SyllableType::ViramaTerminatedCluster, 1);
        }
        if let Some(s) = ce.sak {
            self.consider(opt_zwnj(s), SyllableType::SakotTerminatedCluster, 2);
        }
        self.consider(opt_zwnj(ce.std), SyllableType::StandardCluster, 3);
    }

    fn consider_broken(&mut self, from: Cursor<'a>) {
        let mut b_end = complex_after_start(from).longest(sym_tail(from));
        let (njt, num) = num_tail(from);
        if let Some(c) = njt {
            b_end = max_cursor(b_end, c);
        }
        if let Some(c) = num {
            b_end = max_cursor(b_end, c);
        }
        if b_end.pos > self.start {
            self.consider(opt_zwnj(b_end), SyllableType::BrokenCluster, 9);
        }
    }
}

fn scan_syllable(cur: Cursor<'_>, no_hiero_before: &mut usize) -> (usize, SyllableType) {
    let start = cur.pos;
    let c0 = cur.glyphs[start].indic_cat;
    let mut after_c0 = cur;
    after_c0.advance();

    let mut best = Best {
        start,
        cur: after_c0,
        kind: SyllableType::NonCluster,
        prio: 10,
    };

    match c0 {
        cat::B => best.consider_complex(complex_after_start(after_c0)),
        cat::GB => {
            let ce = complex_after_start(after_c0);
            best.consider_complex(ce);
            let sym_end = ce.longest(sym_tail(after_c0));
            best.consider(opt_zwnj(sym_end), SyllableType::SymbolCluster, 6);
        }
        cat::R | cat::CS => {
            if matches!(after_c0.cat(), Some(cat::B | cat::GB)) {
                let mut after_c1 = after_c0;
                after_c1.advance();
                best.consider_complex(complex_after_start(after_c1));
            } else if c0 == cat::R {
                best.consider_broken(after_c0);
            }
        }
        cat::N => {
            let (njt, num) = num_tail(after_c0);
            if let Some(c) = njt {
                best.consider(opt_zwnj(c), SyllableType::NumberJoinerTerminatedCluster, 4);
            }
            best.consider(
                opt_zwnj(num.unwrap_or(after_c0)),
                SyllableType::NumeralCluster,
                5,
            );
        }
        cat::O => {
            let sym_end = complex_after_start(after_c0).longest(sym_tail(after_c0));
            best.consider(opt_zwnj(sym_end), SyllableType::SymbolCluster, 6);
        }
        cat::SB => {
            let sym_end = complex_after_start(after_c0).longest(sym_tail(after_c0));
            best.consider(opt_zwnj(sym_end), SyllableType::SymbolCluster, 6);
            if start >= *no_hiero_before
                && let Some(he) = hieroglyph_end(cur, no_hiero_before)
            {
                best.consider(opt_zwnj(he), SyllableType::HieroglyphCluster, 7);
            }
        }
        cat::G => {
            if let Some(he) = hieroglyph_end(cur, no_hiero_before) {
                best.consider(opt_zwnj(he), SyllableType::HieroglyphCluster, 7);
            }
        }
        cat::FM_PST => {
            // Standalone `FMPst` ties rule 8 (`NonCluster`) vs rule 9 (`BrokenCluster`); rule 8
            // wins, while `FMPst ZWNJ` extends rule 9 to length 2 and wins as `BrokenCluster`.
            best.consider(after_c0, SyllableType::NonCluster, 8);
            best.consider(opt_zwnj(after_c0), SyllableType::BrokenCluster, 9);
        }
        cat::ZWNJ => {
            // `broken_cluster` is nullable in `use_machine.rl`, so a standalone included `ZWNJ`
            // matches `broken_cluster ZWNJ?` (rule 9) over `other` (rule 10).
            best.consider(after_c0, SyllableType::BrokenCluster, 9);
        }
        _ => best.consider_broken(cur),
    }

    (best.cur.pos, best.kind)
}
