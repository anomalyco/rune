//! N-gram similarity scoring, upper-bound pruning, stack-backed ASCII fast paths, candidate
//! ranking, and compact affix flag sets for [`super`] (`#![no_std]` + `alloc`).

use alloc::string::String;
use alloc::vec::Vec;

use super::super::MAX_SUGGEST_CHARS;
use super::MAX_NGRAM_BYTES;
use super::MAX_NGRAM_CANDIDATES;
use super::MAX_NGRAM_SCORED;
use crate::flags::Flag;
use crate::flags::contains_flag;

/// Compact set of Hunspell [`Flag`] values: inline 256-bit bitset for flags `< 256`, sorted
/// overflow `Vec` only for flags `>= 256`.
#[derive(Clone)]
pub(super) struct FlagSet {
    low: [u64; 4],
    high: Vec<Flag>,
}

impl FlagSet {
    #[inline]
    pub(super) const fn new() -> Self {
        Self { low: [0; 4], high: Vec::new() }
    }

    #[inline]
    pub(super) fn is_empty(&self) -> bool {
        (self.low[0] | self.low[1] | self.low[2] | self.low[3]) == 0 && self.high.is_empty()
    }

    #[inline]
    pub(super) fn insert(&mut self, flag: Flag) {
        if flag < 256 {
            self.low[(flag >> 6) as usize] |= 1u64 << (flag & 63);
        } else if let Err(pos) = self.high.binary_search(&flag) {
            self.high.insert(pos, flag);
        }
    }

    #[inline]
    pub(super) fn contains(&self, flag: Flag) -> bool {
        if flag < 256 {
            (self.low[(flag >> 6) as usize] & (1u64 << (flag & 63))) != 0
        } else {
            contains_flag(&self.high, flag)
        }
    }
}

#[inline]
pub(super) fn char_bit(ch: char) -> u64 {
    1u64 << (u32::from(ch) & 63)
}

/// Computes an exact 128-bit presence mask over the ASCII-lowercased bytes of an ASCII slice.
#[inline]
pub(super) fn ascii_lower_bits(bytes: &[u8]) -> u128 {
    let mut bits = 0u128;
    for &b in bytes {
        bits |= 1u128 << b.to_ascii_lowercase();
    }
    bits
}

/// Folds a 128-bit ASCII byte mask into the exact 64-bit [`char_bit`] mask.
#[inline]
pub(super) fn ascii_bits_to_mask64(bits: u128) -> u64 {
    (bits as u64) | ((bits >> 64) as u64)
}

/// Computes the 64-bit [`char_bit`] mask for lowercased ASCII bytes without widening to `char`.
#[cfg(test)]
#[inline]
pub(super) fn ascii_char_mask(bytes: &[u8]) -> u64 {
    ascii_bits_to_mask64(ascii_lower_bits(bytes))
}

#[inline]
fn bigram_bit_u32(a: u32, b: u32) -> u64 {
    let h = u64::from(a).wrapping_mul(0x9E37_79B1_85EB_CA87)
        ^ u64::from(b).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
    1u64 << (h >> 58)
}

#[inline]
fn trigram_bit_u32(a: u32, b: u32, c: u32) -> u64 {
    let h = u64::from(a).wrapping_mul(0x9E37_79B1_85EB_CA87)
        ^ u64::from(b).wrapping_mul(0xC2B2_AE3D_27D4_EB4F)
        ^ u64::from(c).wrapping_mul(0x1656_67B1_9E37_79F9);
    1u64 << (h >> 58)
}

/// Stack-backed per-position 64-bit bloom bits for 2-grams and 3-grams of a lowercase needle up to
/// [`MAX_SUGGEST_CHARS`] scalars long.
pub(super) struct NeedleNgrams {
    len: usize,
    bi_bits: [u64; MAX_SUGGEST_CHARS],
    tri_bits: [u64; MAX_SUGGEST_CHARS],
}

impl NeedleNgrams {
    pub(super) fn new(needle: &[char]) -> Option<Self> {
        if needle.len() > MAX_SUGGEST_CHARS {
            return None;
        }
        let mut bi_bits = [0u64; MAX_SUGGEST_CHARS];
        let mut tri_bits = [0u64; MAX_SUGGEST_CHARS];
        for (slot, w) in bi_bits.iter_mut().zip(needle.windows(2)) {
            *slot = bigram_bit_u32(u32::from(w[0]), u32::from(w[1]));
        }
        for (slot, w) in tri_bits.iter_mut().zip(needle.windows(3)) {
            *slot = trigram_bit_u32(u32::from(w[0]), u32::from(w[1]), u32::from(w[2]));
        }
        Some(Self { len: needle.len(), bi_bits, tri_bits })
    }
}

/// Returns the non-negative length-mismatch penalty `max(diff - 2, 0)` used by [`ngram_3`].
#[inline]
pub(super) fn ngram_penalty(l1: usize, l2: usize, any_mismatch: bool) -> i32 {
    let diff = if any_mismatch { l2.abs_diff(l1) as i32 } else { l2 as i32 - l1 as i32 };
    (diff - 2).max(0)
}

#[inline]
fn max_raw_for_len(l1: usize, max_n: usize) -> i32 {
    let n = l1 as i32;
    match max_n { 0 => 0, 1 => n, 2 => 2 * n - 1, _ => 3 * n - 3 }
}

/// Returns the tightest length-only upper bound on [`ngram_3`] for scalar lengths `l1` and `l2`.
#[inline]
pub(super) fn ngram_len_upper_bound(l1: usize, l2: usize, any_mismatch: bool) -> i32 {
    max_raw_for_len(l1, l1.min(l2).min(3)) - ngram_penalty(l1, l2, any_mismatch)
}

/// Returns a sound upper bound on [`ngram_3`] from exact 1-gram hits `m1`, consecutive 2-hit runs
/// `adj2`, and consecutive 3-hit runs `adj3`.
#[inline]
pub(super) fn ngram_unigram_upper_bound(m1: i32, adj2: i32, adj3: i32, max_n: usize, penalty: i32) -> i32 {
    (match max_n { 0 => 0, 1 => m1, 2 => m1 + adj2, _ => m1 + adj2 + adj3 }) - penalty
}

#[inline]
fn matches_floor(score: i32, floor: Option<i32>) -> Option<i32> {
    match floor { Some(min_score) if score <= min_score => None, _ => Some(score) }
}

#[inline]
fn gate_len(l1: usize, l2: usize, any_mismatch: bool, floor: Option<i32>) -> Option<(usize, i32)> {
    let (max_n, penalty) = (l1.min(l2).min(3), ngram_penalty(l1, l2, any_mismatch));
    matches_floor(max_raw_for_len(l1, max_n) - penalty, floor).map(|_| (max_n, penalty))
}

#[inline]
fn count_unigrams<T: Copy>(needle: &[T], has: impl Fn(T) -> bool) -> (i32, i32, i32) {
    let (mut m1, mut adj2, mut adj3, mut run) = (0i32, 0i32, 0i32, 0u32);
    for &item in needle {
        if has(item) {
            m1 += 1;
            run += 1;
            adj2 += i32::from(run >= 2);
            adj3 += i32::from(run >= 3);
        } else {
            run = 0;
        }
    }
    (m1, adj2, adj3)
}

#[inline]
fn lower_ascii_into(src: &[u8], dst: &mut [u8]) {
    for (d, &b) in dst.iter_mut().zip(src.iter()) {
        *d = b.to_ascii_lowercase();
    }
}

#[inline]
fn widen_ascii_lower(src: &[u8], out: &mut Vec<char>) {
    out.clear();
    out.extend(src.iter().map(|&b| char::from(b.to_ascii_lowercase())));
}

#[inline]
fn char_in_ascii_bits(ch: char, hay_bits: u128) -> bool {
    let cp = u32::from(ch);
    cp < 128 && (hay_bits & (1u128 << cp)) != 0
}

/// Finishes `n = 2` and `n = 3` scoring once the unigram pass cleared the floor bound.
fn score_bi_tri<T: Copy + Eq>(
    needle: &[T], pre: Option<&NeedleNgrams>, haystack: &[T], m1: i32, adj3: i32,
    want_tri: bool, penalty: i32, floor: Option<i32>,
    to_u32: impl Fn(T) -> u32, may_contain: impl Fn(T) -> bool,
) -> Option<i32> {
    let pre = pre.filter(|p| p.len == needle.len());
    let (mut bi_mask, mut tri_mask, mut prev2, mut prev1) = (0u64, 0u64, 0u32, 0u32);
    for (i, &item) in haystack.iter().enumerate() {
        let cur = to_u32(item);
        if i >= 1 {
            bi_mask |= bigram_bit_u32(prev1, cur);
            if i >= 2 && want_tri {
                tri_mask |= trigram_bit_u32(prev2, prev1, cur);
            }
        }
        prev2 = prev1;
        prev1 = cur;
    }
    let mut m2 = 0i32;
    for (idx, sub) in needle.windows(2).enumerate() {
        if may_contain(sub[0]) && may_contain(sub[1]) {
            let bit = pre.map_or_else(|| bigram_bit_u32(to_u32(sub[0]), to_u32(sub[1])), |p| p.bi_bits[idx]);
            if (bi_mask & bit) != 0 && haystack.windows(2).any(|w| w == sub) {
                m2 += 1;
            }
        }
    }
    let score = m1 + m2;
    if m2 == 0 || !want_tri {
        return matches_floor(score - penalty, floor);
    }
    if floor.is_some_and(|f| score + adj3.min(m2 - 1) - penalty <= f) {
        return None;
    }
    let mut m3 = 0i32;
    for (idx, sub) in needle.windows(3).enumerate() {
        if may_contain(sub[0]) && may_contain(sub[1]) && may_contain(sub[2]) {
            let bit = pre.map_or_else(|| trigram_bit_u32(to_u32(sub[0]), to_u32(sub[1]), to_u32(sub[2])), |p| p.tri_bits[idx]);
            if (tri_mask & bit) != 0 && haystack.windows(3).any(|w| w == sub) {
                m3 += 1;
            }
        }
    }
    matches_floor(score + m3 - penalty, floor)
}

/// Writes the Unicode lowercase scalars of `s` into `out` and returns their 64-bit presence mask.
///
/// Stops once `out.len() > MAX_SUGGEST_CHARS`; callers must reject `out.len() > MAX_SUGGEST_CHARS`.
pub(super) fn fold_lowercase(s: &str, out: &mut Vec<char>) -> u64 {
    out.clear();
    let mut mask = 0u64;
    for ch in s.chars() {
        for lc in ch.to_lowercase() {
            if out.len() > MAX_SUGGEST_CHARS {
                return 0;
            }
            out.push(lc);
            mask |= char_bit(lc);
        }
    }
    mask
}

/// Inserts `item` into `list` ordered by `better` (strictly preferred first), keeping at most
/// `cap` elements without invoking `core::slice::sort`.
pub(super) fn insert_top<T>(list: &mut Vec<T>, cap: usize, item: T, better: impl Fn(&T, &T) -> bool) {
    if cap == 0 || (list.len() >= cap && !better(&item, &list[cap - 1])) {
        return;
    }
    if list.len() == cap {
        list.pop();
    }
    let mut pos = list.len();
    while pos > 0 && better(&item, &list[pos - 1]) {
        pos -= 1;
    }
    list.insert(pos, item);
}

/// Computes Hunspell-style cumulative `1..=3`-gram similarity of `needle` in `haystack` minus
/// `max(diff - 2, 0)` (`LONGER_WORSE` when `!any_mismatch`, `ANY_MISMATCH` when `any_mismatch`).
pub(super) fn ngram_3(needle: &[char], pre: Option<&NeedleNgrams>, haystack: &[char], hay_mask: u64, any_mismatch: bool) -> i32 {
    ngram_3_chars_bounded(needle, pre, haystack, hay_mask, any_mismatch, None).unwrap_or(i32::MIN)
}

/// Computes the exact [`ngram_3`] score when strictly greater than `floor` (or always when `floor`
/// is `None`), returning `None` once a length, 1-gram, or 2-gram upper bound proves `<= floor`.
pub(super) fn ngram_3_chars_bounded(
    needle: &[char], pre: Option<&NeedleNgrams>, haystack: &[char], hay_mask: u64,
    any_mismatch: bool, floor: Option<i32>,
) -> Option<i32> {
    let (max_n, penalty) = gate_len(needle.len(), haystack.len(), any_mismatch, floor)?;
    if max_n == 0 {
        return matches_floor(-penalty, floor);
    }
    let (mut hay_all_ascii, mut hay_ascii_bits) = (true, 0u128);
    for &ch in haystack {
        let cp = u32::from(ch);
        if cp < 128 { hay_ascii_bits |= 1u128 << cp; } else { hay_all_ascii = false; }
    }
    let may_have = |ch: char| {
        let cp = u32::from(ch);
        if cp < 128 { (hay_ascii_bits & (1u128 << cp)) != 0 } else { !hay_all_ascii && (hay_mask & char_bit(ch)) != 0 }
    };
    let (m1, adj2, adj3) = count_unigrams(needle, |ch| {
        may_have(ch) && (u32::from(ch) < 128 || haystack.contains(&ch))
    });
    if floor.is_some_and(|f| ngram_unigram_upper_bound(m1, adj2, adj3, max_n, penalty) <= f) {
        return None;
    }
    if max_n < 2 || adj2 == 0 {
        return matches_floor(m1 - penalty, floor);
    }
    score_bi_tri(needle, pre, haystack, m1, adj3, max_n >= 3 && adj3 > 0, penalty, floor, u32::from, may_have)
}

/// Scores an arbitrary `needle` against a raw ASCII `hay_raw`, widening into `out_lc` only when
/// `n >= 2` is needed (or `fill_on_early` is `true` and `Some(_)` is returned).
pub(super) fn ngram_3_chars_ascii_hay(
    needle: &[char], pre: Option<&NeedleNgrams>, hay_raw: &[u8], hay_bits: u128,
    any_mismatch: bool, floor: Option<i32>, out_lc: &mut Vec<char>, fill_on_early: bool,
) -> Option<i32> {
    let (max_n, penalty) = gate_len(needle.len(), hay_raw.len(), any_mismatch, floor)?;
    let (m1, adj2, adj3) = count_unigrams(needle, |ch| char_in_ascii_bits(ch, hay_bits));
    if floor.is_some_and(|f| ngram_unigram_upper_bound(m1, adj2, adj3, max_n, penalty) <= f) {
        return None;
    }
    if max_n < 2 || adj2 == 0 {
        let score = matches_floor(m1 - penalty, floor)?;
        if fill_on_early { widen_ascii_lower(hay_raw, out_lc); }
        return Some(score);
    }
    widen_ascii_lower(hay_raw, out_lc);
    score_bi_tri(
        needle, pre, out_lc.as_slice(), m1, adj3, max_n >= 3 && adj3 > 0, penalty, floor,
        u32::from, |ch| char_in_ascii_bits(ch, hay_bits),
    )
}

/// Scores a lowercased ASCII `needle` against a raw ASCII `hay_raw`, returning `None` whenever the
/// exact [`ngram_3`] score is `<= floor`. Uses a stack `[u8; MAX_SUGGEST_CHARS]` buffer and spills
/// to `Vec<u8>` only when `hay_raw.len() > MAX_SUGGEST_CHARS`. When `out_lower` is `Some(buf)`,
/// `Some(_)` is returned, and `hay_raw.len() <= MAX_SUGGEST_CHARS`, `buf[..hay_raw.len()]` holds
/// the ASCII-lowercased bytes of `hay_raw`.
pub(super) fn ngram_3_ascii_above(
    needle: &[u8], pre: Option<&NeedleNgrams>, hay_raw: &[u8], hay_bits: u128,
    any_mismatch: bool, floor: Option<i32>, out_lower: Option<&mut [u8; MAX_SUGGEST_CHARS]>,
) -> Option<i32> {
    let l2 = hay_raw.len();
    let (max_n, penalty) = gate_len(needle.len(), l2, any_mismatch, floor)?;
    let (m1, adj2, adj3) = count_unigrams(needle, |b| (hay_bits & (1u128 << b)) != 0);
    if floor.is_some_and(|f| ngram_unigram_upper_bound(m1, adj2, adj3, max_n, penalty) <= f) {
        return None;
    }
    if max_n < 2 || adj2 == 0 {
        let score = matches_floor(m1 - penalty, floor)?;
        if let Some(buf) = out_lower {
            if l2 <= MAX_SUGGEST_CHARS { lower_ascii_into(hay_raw, &mut buf[..l2]); }
        }
        return Some(score);
    }
    let mut local_stack = [0u8; MAX_SUGGEST_CHARS];
    let mut spill = Vec::new();
    let hay_lc: &[u8] = if l2 <= MAX_SUGGEST_CHARS {
        let dst = match out_lower { Some(buf) => &mut buf[..l2], None => &mut local_stack[..l2] };
        lower_ascii_into(hay_raw, dst);
        dst
    } else {
        spill.extend(hay_raw.iter().map(u8::to_ascii_lowercase));
        &spill
    };
    score_bi_tri(
        needle, pre, hay_lc, m1, adj3, max_n >= 3 && adj3 > 0, penalty, floor, u32::from,
        |b| (hay_bits & (1u128 << b)) != 0,
    )
}

/// Computes the longest common subsequence length of `a` and `b` using two caller-owned rows of
/// length at least `b.len() + 1`.
pub(super) fn lcs_len<'a, T: Copy + Eq>(a: &[T], b: &[T], prev: &'a mut [u16], curr: &'a mut [u16]) -> usize {
    let row_len = b.len() + 1;
    let mut prev = &mut prev[..row_len];
    let mut curr = &mut curr[..row_len];
    prev.fill(0);
    for &ca in a {
        curr[0] = 0;
        for (j, &cb) in b.iter().enumerate() {
            curr[j + 1] = if ca == cb { prev[j] + 1 } else { prev[j + 1].max(curr[j]) };
        }
        core::mem::swap(&mut prev, &mut curr);
    }
    usize::from(prev[b.len()])
}

fn rank_score<'a, T: Copy + Eq>(
    needle: &[T], cand: &[T], ng: i32, worst: Option<i32>, prev: &'a mut [u16], curr: &'a mut [u16],
) -> Option<i32> {
    let lcp = needle.iter().zip(cand.iter()).take_while(|(x, y)| x == y).count().min(2) as i32;
    let rcp = needle.iter().rev().zip(cand.iter().rev()).take_while(|(x, y)| x == y).count().min(2) as i32;
    let base = 2 * ng - (needle.len().abs_diff(cand.len()) as i32) + lcp + rcp;
    let max_lcs = needle.len().min(cand.len()) as i32;
    if worst.is_some_and(|w| base + 2 * max_lcs <= w) {
        return None;
    }
    matches_floor(base + 2 * (lcs_len(cand, needle, prev, curr) as i32), worst)
}

pub(super) struct ScoredCand {
    pub(super) score: i32,
    pub(super) word: String,
}

/// Bounded Phase-2B candidate ranker retaining the top [`MAX_NGRAM_SCORED`] unique surface forms.
pub(super) struct NgramScorer<'a> {
    input_lc: &'a [char],
    input_ascii: Option<&'a [u8]>,
    needle_ngrams: Option<&'a NeedleNgrams>,
    cand_lc: Vec<char>,
    lcs_prev: [u16; MAX_SUGGEST_CHARS + 1],
    lcs_curr: [u16; MAX_SUGGEST_CHARS + 1],
    pub(super) scored: Vec<ScoredCand>,
    candidates: usize,
}

impl<'a> NgramScorer<'a> {
    pub(super) fn new(input_lc: &'a [char], input_ascii: Option<&'a [u8]>, needle_ngrams: Option<&'a NeedleNgrams>) -> Self {
        Self {
            input_lc, input_ascii, needle_ngrams, cand_lc: Vec::new(),
            lcs_prev: [0u16; MAX_SUGGEST_CHARS + 1], lcs_curr: [0u16; MAX_SUGGEST_CHARS + 1],
            scored: Vec::with_capacity(MAX_NGRAM_SCORED), candidates: 0,
        }
    }

    #[inline]
    pub(super) fn is_full(&self) -> bool {
        self.candidates >= MAX_NGRAM_CANDIDATES
    }

    #[inline]
    fn ng_floor(&self, cand_len: usize, worst: Option<i32>) -> i32 {
        let Some(w) = worst else { return 1 };
        let l1 = self.input_lc.len();
        let min_len = l1.min(cand_len) as i32;
        let rhs = w - 2 * min_len + (l1.abs_diff(cand_len) as i32) - 2 * min_len.min(2);
        1i32.max(rhs.div_euclid(2))
    }

    pub(super) fn consider(&mut self, word: &str) {
        if self.is_full() || word.is_empty() || word.len() > MAX_NGRAM_BYTES {
            return;
        }
        self.candidates += 1;
        let worst = (self.scored.len() >= MAX_NGRAM_SCORED).then(|| self.scored[MAX_NGRAM_SCORED - 1].score);
        let score = if let (Some(input_ascii), true) = (self.input_ascii, word.is_ascii()) {
            let l2 = word.len();
            let floor = self.ng_floor(l2, worst);
            if l2 > MAX_SUGGEST_CHARS || ngram_len_upper_bound(input_ascii.len(), l2, true) <= floor {
                return;
            }
            let mut cand_ascii = [0u8; MAX_SUGGEST_CHARS];
            let Some(ng) = ngram_3_ascii_above(
                input_ascii, self.needle_ngrams, word.as_bytes(),
                ascii_lower_bits(word.as_bytes()), true, Some(floor), Some(&mut cand_ascii),
            ) else { return };
            rank_score(input_ascii, &cand_ascii[..l2], ng, worst, &mut self.lcs_prev, &mut self.lcs_curr)
        } else {
            let ng = if word.is_ascii() {
                let l2 = word.len();
                let floor = self.ng_floor(l2, worst);
                if l2 > MAX_SUGGEST_CHARS || ngram_len_upper_bound(self.input_lc.len(), l2, true) <= floor {
                    return;
                }
                ngram_3_chars_ascii_hay(
                    self.input_lc, self.needle_ngrams, word.as_bytes(),
                    ascii_lower_bits(word.as_bytes()), true, Some(floor), &mut self.cand_lc, true,
                )
            } else {
                let mask = fold_lowercase(word, &mut self.cand_lc);
                if self.cand_lc.is_empty() || self.cand_lc.len() > MAX_SUGGEST_CHARS { return; }
                let floor = self.ng_floor(self.cand_lc.len(), worst);
                ngram_3_chars_bounded(self.input_lc, self.needle_ngrams, &self.cand_lc, mask, true, Some(floor))
            };
            let Some(ng) = ng else { return };
            rank_score(self.input_lc, &self.cand_lc, ng, worst, &mut self.lcs_prev, &mut self.lcs_curr)
        };
        let Some(score) = score else { return };
        if self.scored.iter().any(|entry| entry.word.as_str() == word) {
            return;
        }
        insert_top(&mut self.scored, MAX_NGRAM_SCORED, ScoredCand { score, word: String::from(word) }, |a, b| a.score > b.score);
    }
}
