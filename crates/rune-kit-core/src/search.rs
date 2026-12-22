//! Search that matches as a person expects in every language:
//! case by Unicode's full case folding (`ß` and `ẞ` as `ss`, compatibility ligatures `ﬁ` as `fi`
//! and `ﬀ` as `ff`, long `ſ` as `s`, final `ς` and Greek symbol variants as their letters, `İ` and
//! decomposed `I\u{0307}` as `i`, and in Turkish and Azerbaijani `I` as `ı`), full-width ASCII and
//! half-width katakana as their usual forms (`ＡＰＩ` as `API`, `ﾃｽﾄ` as `テスト`, `ｶﾞ` as `ガ`),
//! canonical NFC/NFD equivalence across grapheme clusters (`café` and `cafe\u{0301}`, reordered
//! combining marks, Hangul Jamo, kana dakuten), and accents asymmetrically: a query with no accents
//! matches with or without them (`viet` finds `Việt`, `lodz` finds `Łódź`, `kocka` finds
//! `koc\u{030C}ka`), a query with one matches only that (`tiếng` skips `tieng`), as Safari's and VS
//! Code's find do. Hiragana and katakana stay apart, as Chrome's find keeps them. Matches are byte
//! ranges of the text as given, whatever folding changed in length.
//!
//! The decomposition is `rune-unicode`'s NFD over UAX #29 extended grapheme clusters
//! (`rune::text::segmenter::grapheme_indices`); the rest is the few tables below. No other data.
//! `Case::Folded` finds the same way in rendered Markdown.

use std::ops::Range;

use rune::text::segmenter::grapheme_indices;
use rune_unicode::decompose_nfd;

/// Map sentinel for bytes inside a single grapheme (combining marks, Hangul Jamo tails, multi-byte
/// UTF-8 continuations): strictly rejected as match boundaries so queries never half-match a
/// grapheme.
const MID_GRAPHEME: usize = usize::MAX;

/// Map sentinel for internal letter boundaries inside a multi-letter expansion (`ﬁ` -> `f|i`,
/// `ß` -> `s|s`, `æ` -> `a|e`): matches starting or ending here widen to the enclosing source
/// character rather than failing.
const MID_LIGATURE: usize = usize::MAX - 1;

/// How a search folds: Unicode's case folding, widths and accents (see the module), with
/// Turkish and Azerbaijani's dotted and dotless i where the interface is in one of them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Fold {
    /// `I` folds to dotless `ı`, `İ` to `i`.
    turkic: bool,
}

impl Fold {
    /// The folding for interface language `tag` (BCP 47: `tr` and `az` fold `I` to `ı`).
    pub fn for_language(tag: &str) -> Fold {
        Fold { turkic: tag.starts_with("tr") || tag.starts_with("az") }
    }

    /// Non-overlapping matches of `query` in `text`, byte ranges of `text`.
    pub fn find(self, text: &str, query: &str) -> Vec<Range<usize>> {
        if text.is_empty() || query.is_empty() {
            return Vec::new();
        }
        if text.is_ascii() && query.is_ascii() && !self.turkic {
            let mut matches = Vec::new();
            scan_ascii(text.as_bytes(), query.as_bytes(), |r| {
                matches.push(r);
                false
            });
            return matches;
        }
        let mut scratch = FoldScratch::default();
        FoldSearcher::new(self, query).find(text, &mut scratch)
    }

    /// Whether `text` holds `query` (trimmed); an empty query matches everything.
    pub fn contains(self, text: &str, query: &str) -> bool {
        let query = query.trim();
        if query.is_empty() {
            return true;
        }
        if text.is_empty() {
            return false;
        }
        if text.is_ascii() && query.is_ascii() && !self.turkic {
            return scan_ascii(text.as_bytes(), query.as_bytes(), |_| true);
        }
        let mut scratch = FoldScratch::default();
        FoldSearcher::new(self, query).contains(text, &mut scratch)
    }
}

/// Caller-owned scratch buffers reused across repeated [`FoldSearcher`] calls so steady-state
/// searches over many blocks allocate no intermediate heap buffers.
///
/// Holds no thread-local state and implements [`Send`] and [`Sync`].
#[derive(Clone, Debug, Default)]
pub struct FoldScratch {
    hay: String,
    map: Vec<usize>,
    scratch: String,
    nfd: String,
    pi: Vec<usize>,
}

/// A query folded once under a [`Fold`] mode for repeated matching against many haystacks with a
/// reusable [`FoldScratch`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FoldSearcher {
    fold: Fold,
    needle: String,
    strip: bool,
    ascii: bool,
}

impl FoldSearcher {
    /// Compiles `query` once under `fold` (without trimming whitespace).
    pub fn new(fold: Fold, query: &str) -> Self {
        if query.is_empty() {
            return Self { fold, needle: String::new(), strip: true, ascii: !fold.turkic };
        }
        if query.is_ascii() && !fold.turkic {
            return Self { fold, needle: query.to_ascii_lowercase(), strip: true, ascii: true };
        }
        let mut scratch = FoldScratch::default();
        let strip = !scratch.accented(query);
        scratch.fold_into(fold.turkic, query, strip);
        Self { fold, needle: scratch.hay, strip, ascii: false }
    }

    /// The [`Fold`] mode this searcher was compiled with.
    pub const fn fold(&self) -> Fold {
        self.fold
    }

    /// Whether the compiled query is empty and never yields a match.
    pub fn is_empty(&self) -> bool {
        self.needle.is_empty()
    }

    /// Non-overlapping matches of the compiled query in `text`, byte ranges of `text`, reusing
    /// `scratch` for any folding buffers.
    pub fn find(&self, text: &str, scratch: &mut FoldScratch) -> Vec<Range<usize>> {
        let mut matches = Vec::new();
        self.find_into(text, scratch, &mut matches);
        matches
    }

    /// Appends non-overlapping matches of the compiled query in `text` (byte ranges of `text`) to
    /// `out`, reusing `scratch` for any folding buffers.
    pub fn find_into(&self, text: &str, scratch: &mut FoldScratch, out: &mut Vec<Range<usize>>) {
        self.for_each_match(text, scratch, |r| out.push(r));
    }

    /// Whether `text` holds at least one valid match of the compiled query, stopping on the first
    /// match without allocating a result [`Vec`]. Matches `!self.find(text, scratch).is_empty()`
    /// (unlike [`Fold::contains`], the query is not trimmed and an empty query returns `false`).
    pub fn contains(&self, text: &str, scratch: &mut FoldScratch) -> bool {
        self.scan(text, scratch, |_| true)
    }

    /// Invokes `visit` for each non-overlapping match of the compiled query in `text` as a byte
    /// range of `text`, reusing `scratch` without allocating an intermediate match [`Vec`].
    pub(crate) fn for_each_match(
        &self,
        text: &str,
        scratch: &mut FoldScratch,
        mut visit: impl FnMut(Range<usize>),
    ) {
        self.scan(text, scratch, |r| {
            visit(r);
            false
        });
    }

    /// Visits non-overlapping matches of the compiled query in `text` as source UTF-8 byte ranges.
    /// Stops early and returns `true` as soon as `visit` returns `true`.
    fn scan(
        &self,
        text: &str,
        scratch: &mut FoldScratch,
        mut visit: impl FnMut(Range<usize>) -> bool,
    ) -> bool {
        if text.is_empty() || self.needle.is_empty() {
            return false;
        }
        if self.ascii && text.is_ascii() {
            return scan_ascii(text.as_bytes(), self.needle.as_bytes(), visit);
        }
        scratch.fold_into(self.fold.turkic, text, self.strip);
        let hay = scratch.hay.as_str();
        let map = scratch.map.as_slice();
        let needle = self.needle.as_str();
        let mut pos = 0usize;
        let mut last_end = 0usize;
        while let Some(rel) = hay[pos..].find(needle) {
            let f0 = pos + rel;
            let f1 = f0 + needle.len();
            if let Some((s0, s1, w1)) = resolve_match(map, f0, f1) {
                if s0 >= last_end {
                    if visit(s0..s1) {
                        return true;
                    }
                    last_end = s1;
                }
                pos = w1;
            } else {
                return scan_kmp(hay, needle, map, f0 + 1, last_end, &mut scratch.pi, visit);
            }
        }
        false
    }
}

/// Low bit of every byte lane in a little-endian `u64` word.
const SWAR_LO: u64 = 0x0101_0101_0101_0101u64;

/// High bit of every byte lane in a little-endian `u64` word.
const SWAR_HI: u64 = 0x8080_8080_8080_8080u64;

/// Low seven bits of every byte lane, keeping additions free of cross-lane carry.
const SWAR_LO7: u64 = 0x7f7f_7f7f_7f7f_7f7fu64;

/// ASCII case bit (`0x20`) replicated across every byte lane.
const SWAR_CASE: u64 = 0x2020_2020_2020_2020u64;

/// Sets bit 7 of each byte lane iff that lane equals `b` (no cross-lane carry).
#[inline]
pub(crate) const fn eq_byte(w: u64, b: u8) -> u64 {
    let x = w ^ ((b as u64) * SWAR_LO);
    !((x & SWAR_LO7).wrapping_add(SWAR_LO7) | x) & SWAR_HI
}

/// Reads the first eight bytes of `bytes` as a little-endian `u64`.
#[inline]
pub(crate) fn read_u64_le(bytes: &[u8]) -> u64 {
    let b = &bytes[..8];
    u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}

/// Sets bit 7 of each byte lane iff that lane matches `target` under ASCII case folding.
///
/// Only ASCII alphabetic targets apply `SWAR_CASE` (`0x20`), so non-letters such as `[` (`0x5b`)
/// and `{` (`0x7b`) or `@` (`0x40`) and `` ` `` (`0x60`) never collide.
#[inline]
const fn match_lane(w: u64, target: u8) -> u64 {
    if target.is_ascii_alphabetic() { eq_byte(w | SWAR_CASE, target | 0x20) } else { eq_byte(w, target) }
}

/// Scans non-overlapping ASCII case-insensitive matches of non-empty `needle` in `hay`. Stops
/// early and returns `true` as soon as `visit` returns `true`.
fn scan_ascii(hay: &[u8], needle: &[u8], mut visit: impl FnMut(Range<usize>) -> bool) -> bool {
    let Some(&n_first) = needle.first() else {
        return false;
    };
    let m = needle.len();
    let Some(end) = hay.len().checked_sub(m) else {
        return false;
    };
    if m == 1 {
        let (chunks, tail) = hay.as_chunks::<8>();
        for (chunk_idx, chunk) in chunks.iter().enumerate() {
            let mut mask = match_lane(u64::from_le_bytes(*chunk), n_first);
            let base = chunk_idx * 8;
            while mask != 0 {
                let pos = base + (mask.trailing_zeros() >> 3) as usize;
                if visit(pos..pos + 1) {
                    return true;
                }
                mask &= mask - 1;
            }
        }
        let base = chunks.len() * 8;
        for (offset, &b) in tail.iter().enumerate() {
            if b.eq_ignore_ascii_case(&n_first) && visit(base + offset..base + offset + 1) {
                return true;
            }
        }
        return false;
    }
    let n_last = needle[m - 1];
    let n_mid = &needle[1..m - 1];
    let mut i = 0;
    if let Some(swar_end) = end.checked_sub(7) {
        while i <= swar_end {
            let w_first = read_u64_le(&hay[i..i + 8]);
            let w_last = read_u64_le(&hay[i + m - 1..i + m + 7]);
            let mut mask = match_lane(w_first, n_first) & match_lane(w_last, n_last);
            let mut min_pos = i;
            while mask != 0 {
                let pos = i + (mask.trailing_zeros() >> 3) as usize;
                mask &= mask - 1;
                if pos < min_pos {
                    continue;
                }
                if hay[pos + 1..pos + m - 1].eq_ignore_ascii_case(n_mid) {
                    if visit(pos..pos + m) {
                        return true;
                    }
                    min_pos = pos + m;
                    if min_pos >= i + 8 {
                        break;
                    }
                }
            }
            i = min_pos.max(i + 8);
        }
    }
    while i <= end {
        if hay[i..i + m].eq_ignore_ascii_case(needle) {
            if visit(i..i + m) {
                return true;
            }
            i += m;
        } else {
            i += 1;
        }
    }
    false
}

/// Maps a match over folded bytes `[f0..f1)` back to source bytes `(s0, s1)` plus the widened
/// folded end `w1`. Rejects `MID_GRAPHEME` boundaries; widens `MID_LIGATURE` boundaries to the
/// enclosing source character.
fn resolve_match(map: &[usize], f0: usize, f1: usize) -> Option<(usize, usize, usize)> {
    let (&m0, &m1) = (map.get(f0)?, map.get(f1)?);
    if m0 == MID_GRAPHEME || m1 == MID_GRAPHEME {
        return None;
    }
    let mut w0 = f0;
    if m0 == MID_LIGATURE {
        while w0 > 0 && map[w0] >= MID_LIGATURE {
            w0 -= 1;
        }
    }
    let mut w1 = f1;
    if m1 == MID_LIGATURE {
        while w1 + 1 < map.len() && map[w1] >= MID_LIGATURE {
            w1 += 1;
        }
    }
    let (s0, s1) = (map[w0], map[w1]);
    (s0 < MID_LIGATURE && s1 < MID_LIGATURE && s0 < s1).then_some((s0, s1, w1))
}

/// Linear-time KMP fallback once a candidate match is rejected at a `MID_GRAPHEME` boundary, so
/// overlapping valid matches after a rejected prefix are never skipped and repeated rejections stay
/// `O(hay.len() + needle.len())`. Stops early and returns `true` as soon as `visit` returns `true`.
fn scan_kmp(
    hay: &str,
    needle: &str,
    map: &[usize],
    start: usize,
    mut last_end: usize,
    pi: &mut Vec<usize>,
    mut visit: impl FnMut(Range<usize>) -> bool,
) -> bool {
    let bytes = hay.as_bytes();
    let pat = needle.as_bytes();
    let m = pat.len();
    pi.clear();
    pi.resize(m, 0);
    let mut k = 0usize;
    for i in 1..m {
        while k > 0 && pat[k] != pat[i] {
            k = pi[k - 1];
        }
        if pat[k] == pat[i] {
            k += 1;
        }
        pi[i] = k;
    }
    let mut matched = 0usize;
    let mut i = start;
    while i < bytes.len() {
        while matched > 0 && pat[matched] != bytes[i] {
            matched = pi[matched - 1];
        }
        if pat[matched] == bytes[i] {
            matched += 1;
        }
        if matched == m {
            let (f0, f1) = (i + 1 - m, i + 1);
            if let Some((s0, s1, w1)) = resolve_match(map, f0, f1) {
                if s0 >= last_end {
                    if visit(s0..s1) {
                        return true;
                    }
                    last_end = s1;
                }
                matched = 0;
                i = w1;
                continue;
            }
            matched = pi[matched - 1];
        }
        i += 1;
    }
    false
}

#[inline]
fn is_fast_ascii(b: u8, turkic: bool) -> bool {
    b < 0x80 && b != b'\r' && !(turkic && b == b'I')
}

/// Whether `bytes[i]` (at a grapheme boundary) is guaranteed to form a standalone 1-byte grapheme
/// that folds by `to_ascii_lowercase` alone: `bytes[i]` is safe ASCII and no non-ASCII byte (such
/// as a combining mark like `e\u{0301}`) or `\r` immediately follows it.
#[inline]
fn can_fast_forward(bytes: &[u8], i: usize, turkic: bool) -> bool {
    is_fast_ascii(bytes[i], turkic)
        && bytes.get(i + 1).is_none_or(|&next| next < 0x80 && next != b'\r')
}

/// Returns the exclusive end of the maximal fast-forwardable ASCII run starting at grapheme
/// boundary `start`.
#[inline]
fn fast_ascii_run_end(bytes: &[u8], start: usize, turkic: bool) -> usize {
    let mut end = start;
    let (chunks, _) = bytes[start..].as_chunks::<8>();
    for chunk in chunks {
        let w = u64::from_le_bytes(*chunk);
        if (w & SWAR_HI) != 0 || eq_byte(w, b'\r') != 0 || (turkic && eq_byte(w, b'I') != 0) {
            break;
        }
        end += 8;
    }
    while end < bytes.len() && is_fast_ascii(bytes[end], turkic) {
        end += 1;
    }
    // Hold back the final ASCII byte when followed by a non-ASCII byte (which may be a combining
    // mark or joiner extending the same grapheme cluster) or `\r`. When `end == bytes.len()`
    // nothing follows; when `bytes[end] == b'I'` in Turkic mode, UAX #29 still guarantees a break
    // between any non-`\r` ASCII byte and `'I'`.
    if end > start && end < bytes.len() && (bytes[end] >= 0x80 || bytes[end] == b'\r') {
        end -= 1;
    }
    end
}

impl FoldScratch {
    /// Creates an empty scratch buffer set without allocating until first use.
    pub const fn new() -> Self {
        Self { hay: String::new(), map: Vec::new(), scratch: String::new(), nfd: String::new(), pi: Vec::new() }
    }

    /// Whether `query` names an accent or a letter that folds to plain Latin (`ł`, `ø`, `æ`):
    /// then the text must have it too. `"İ"` and its NFD form `"I\u{0307}"` stay unaccented so
    /// `"İ"` still folds to plain `'i'`.
    fn accented(&mut self, query: &str) -> bool {
        if query.is_ascii() {
            return false;
        }
        for (_, g) in grapheme_indices(query) {
            if g.is_ascii() {
                continue;
            }
            normalize_width_kana(g, &mut self.scratch);
            decompose_nfd(&self.scratch, &mut self.nfd);
            let rest = self.nfd.strip_prefix("I\u{0307}").unwrap_or(&self.nfd);
            if rest.chars().any(|c| is_mark(c) || c.to_lowercase().any(|lc| plain_letter(lc).is_some())) {
                return true;
            }
        }
        false
    }

    /// Folds `s` into `self.hay`, and writes into `self.map` for each byte of the result (plus
    /// one past the end) the source byte where its grapheme starts, `MID_LIGATURE` at an internal
    /// letter boundary of a multi-letter expansion, or `MID_GRAPHEME` inside a grapheme.
    fn fold_into(&mut self, turkic: bool, s: &str, strip: bool) {
        self.hay.clear();
        self.map.clear();
        self.scratch.clear();
        self.nfd.clear();
        self.hay.reserve(s.len());
        self.map.reserve(s.len() + 1);
        let bytes = s.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            let end = fast_ascii_run_end(bytes, i, turkic);
            if end > i {
                self.map.extend(i..end);
                let out_start = self.hay.len();
                self.hay.push_str(&s[i..end]);
                self.hay[out_start..].make_ascii_lowercase();
                i = end;
                continue;
            }
            let base = i;
            for (rel, g) in grapheme_indices(&s[base..]) {
                let at = base + rel;
                if g.len() == 1 {
                    let b = g.as_bytes()[0];
                    self.map.push(at);
                    if b == b'I' && turkic {
                        self.hay.push('ı');
                        self.map.resize(self.hay.len(), MID_GRAPHEME);
                    } else {
                        self.hay.push(b.to_ascii_lowercase() as char);
                    }
                } else if g == "\r\n" {
                    self.hay.push('\r');
                    self.map.push(at);
                    self.hay.push('\n');
                    self.map.push(at + 1);
                } else {
                    self.fold_grapheme(turkic, at, g, strip);
                }
                i = at + g.len();
                if i < bytes.len() && can_fast_forward(bytes, i, turkic) {
                    break;
                }
            }
        }
        self.map.push(s.len());
    }

    fn fold_grapheme(&mut self, turkic: bool, at: usize, g: &str, strip: bool) {
        normalize_width_kana(g, &mut self.scratch);
        decompose_nfd(&self.scratch, &mut self.nfd);
        let out = &mut self.hay;
        let map = &mut self.map;
        let mut first = true;
        let mut has_alpha = false;

        if turkic && self.nfd == "I" {
            push_char(out, map, 'ı', at, &mut first);
            return;
        }

        let rest = if let Some(after) = self.nfd.strip_prefix("I\u{0307}") {
            push_char(out, map, 'i', at, &mut first);
            has_alpha = true;
            after
        } else {
            self.nfd.as_str()
        };

        for c in rest.chars() {
            if c == '\u{0345}' {
                let marker = if first {
                    first = false;
                    at
                } else {
                    MID_LIGATURE
                };
                map.push(marker);
                out.push('ι');
                map.resize(out.len(), MID_GRAPHEME);
                has_alpha = true;
                continue;
            }
            if strip && has_alpha && is_mark(c) {
                continue;
            }
            if c.is_alphabetic() {
                has_alpha = true;
            }
            if let Some(exp) = full_fold(c) {
                push_expansion(out, map, exp, at, &mut first);
                continue;
            }
            let folded = fold_single(c);
            if folded.is_ascii() {
                push_char(out, map, folded.to_ascii_lowercase(), at, &mut first);
                continue;
            }
            for lc in folded.to_lowercase() {
                if strip {
                    if let Some(plain) = plain_letter(lc) {
                        push_expansion(out, map, plain, at, &mut first);
                        continue;
                    }
                }
                push_char(out, map, lc, at, &mut first);
            }
        }
    }
}

fn push_char(out: &mut String, map: &mut Vec<usize>, c: char, at: usize, first: &mut bool) {
    map.push(if *first {
        *first = false;
        at
    } else {
        MID_GRAPHEME
    });
    out.push(c);
    map.resize(out.len(), MID_GRAPHEME);
}

fn push_expansion(out: &mut String, map: &mut Vec<usize>, exp: &str, at: usize, first: &mut bool) {
    for (i, c) in exp.char_indices() {
        let marker = if *first {
            *first = false;
            at
        } else if i > 0 {
            MID_LIGATURE
        } else {
            MID_GRAPHEME
        };
        map.push(marker);
        out.push(c);
        map.resize(out.len(), MID_GRAPHEME);
    }
}

/// Normalizes full-width ASCII, ideographic space, and half-width katakana (joining voiced marks
/// onto the preceding kana) within a single grapheme cluster into `scratch`.
fn normalize_width_kana(g: &str, scratch: &mut String) {
    scratch.clear();
    for c in g.chars() {
        match c as u32 {
            0xFF01..=0xFF5E => scratch.push(char::from_u32(c as u32 - 0xFEE0).unwrap_or(c)),
            0x3000 => scratch.push(' '),
            0xFF61..=0xFF9F => {
                if let Some(voiced) = voice(scratch.chars().next_back(), c) {
                    scratch.pop();
                    scratch.push(voiced);
                } else if !scratch.is_empty() && matches!(c, '\u{FF9E}' | '\u{FF9F}') {
                    scratch.push(if c == '\u{FF9E}' { '\u{3099}' } else { '\u{309A}' });
                } else {
                    scratch.push(halfwidth_kana(c));
                }
            }
            _ => scratch.push(c),
        }
    }
}

/// Multi-character Unicode full case foldings (`CaseFolding.txt` status `F`), including sharp s
/// and Latin/Armenian compatibility ligatures.
fn full_fold(c: char) -> Option<&'static str> {
    Some(match c {
        'ß' | 'ẞ' => "ss",
        '\u{0149}' => "\u{02BC}n",
        '\u{0587}' => "\u{0565}\u{0582}",
        '\u{1E9A}' => "a\u{02BE}",
        '\u{FB00}' => "ff",
        '\u{FB01}' => "fi",
        '\u{FB02}' => "fl",
        '\u{FB03}' => "ffi",
        '\u{FB04}' => "ffl",
        '\u{FB05}' | '\u{FB06}' => "st",
        '\u{FB13}' => "\u{0574}\u{0576}",
        '\u{FB14}' => "\u{0574}\u{0565}",
        '\u{FB15}' => "\u{0574}\u{056B}",
        '\u{FB16}' => "\u{057E}\u{0576}",
        '\u{FB17}' => "\u{0574}\u{056D}",
        _ => return None,
    })
}

/// Single-character Unicode `CaseFolding.txt` status `C` foldings missed by `char::to_lowercase`.
fn fold_single(c: char) -> char {
    match c {
        '\u{00B5}' => 'μ',
        '\u{017F}' => 's',
        'ς' => 'σ',
        '\u{03D0}' => 'β',
        '\u{03D1}' => 'θ',
        '\u{03D5}' => 'φ',
        '\u{03D6}' => 'π',
        '\u{03F0}' => 'κ',
        '\u{03F1}' => 'ρ',
        '\u{03F5}' => 'ε',
        '\u{1C80}' => 'в',
        '\u{1C81}' => 'д',
        '\u{1C82}' => 'о',
        '\u{1C83}' => 'с',
        '\u{1C84}' | '\u{1C85}' => 'т',
        '\u{1C86}' => 'ъ',
        '\u{1C87}' => 'ѣ',
        '\u{1C88}' => 'ꙋ',
        '\u{1FBE}' => 'ι',
        _ => c,
    }
}

/// Combining marks folded away from a query with none: Latin, Greek and Cyrillic diacritics
/// (excluding `U+0345` ypogegrammeni, which case-folds to `'ι'`).
fn is_mark(c: char) -> bool {
    matches!(
        c as u32,
        0x0300..=0x0344
            | 0x0346..=0x036F
            | 0x0483..=0x0489
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x20D0..=0x20FF
            | 0x2DE0..=0x2DFF
            | 0xFE20..=0xFE2F
    )
}

/// Letters with no decomposition that a reader treats as a plain one (lowercase forms).
fn plain_letter(c: char) -> Option<&'static str> {
    Some(match c {
        'ł' => "l",
        'ø' => "o",
        'đ' | 'ð' => "d",
        'ħ' => "h",
        'ŧ' => "t",
        'æ' => "ae",
        'œ' => "oe",
        'þ' => "th",
        _ => return None,
    })
}

/// Half-width katakana U+FF61-FF9F as their full-width forms.
fn halfwidth_kana(c: char) -> char {
    const KANA: [char; 63] = [
        '。', '「', '」', '、', '・', 'ヲ', 'ァ', 'ィ', 'ゥ', 'ェ', 'ォ', 'ャ', 'ュ', 'ョ', 'ッ', 'ー', 'ア', 'イ',
        'ウ', 'エ', 'オ', 'カ', 'キ', 'ク', 'ケ', 'コ', 'サ', 'シ', 'ス', 'セ', 'ソ', 'タ', 'チ', 'ツ', 'テ', 'ト',
        'ナ', 'ニ', 'ヌ', 'ネ', 'ノ', 'ハ', 'ヒ', 'フ', 'ヘ', 'ホ', 'マ', 'ミ', 'ム', 'メ', 'モ', 'ヤ', 'ユ', 'ヨ',
        'ラ', 'リ', 'ル', 'レ', 'ロ', 'ワ', 'ン', '゛', '゜',
    ];
    (c as usize).checked_sub(0xFF61).and_then(|i| KANA.get(i).copied()).unwrap_or(c)
}

/// The voiced form of full-width kana `before` with half-width mark `mark` (ﾞ U+FF9E, ﾟ U+FF9F).
fn voice(before: Option<char>, mark: char) -> Option<char> {
    let before = before? as u32;
    let voiced = match (mark as u32, before) {
        (0xFF9E, 0x30A6) => 0x30F4, // ウ゛ = ヴ
        (0xFF9E, 0x30AB..=0x30C1) if before % 2 == 1 => before + 1, // カ..チ: ガ..ヂ
        (0xFF9E, 0x30C4 | 0x30C6 | 0x30C8) => before + 1, // ツテト: ヅデド
        (0xFF9E, 0x30CF..=0x30DB) if (before - 0x30CF).is_multiple_of(3) => before + 1, // ハ..ホ: バ..ボ
        (0xFF9E, 0x30EF..=0x30F2) => before + 8, // ワヰヱヲﾞ = ヷヸヹヺ
        (0xFF9F, 0x30CF..=0x30DB) if (before - 0x30CF).is_multiple_of(3) => before + 2, // ハ..ホ: パ..ポ
        _ => return None,
    };
    char::from_u32(voiced)
}

#[cfg(test)]
#[path = "search_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "search_fast_tests.rs"]
mod fast_tests;
