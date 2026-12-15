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
//! The decomposition is `icu_normalizer`'s NFD (already linked by Parley) over UAX #29 extended
//! grapheme clusters (`rune::text::segmenter::grapheme_indices`); the rest is the few tables below.
//! No other data. `Case::Folded` finds the same way in rendered Markdown.

use std::ops::Range;

use icu_normalizer::DecomposingNormalizerBorrowed;
use rune::text::segmenter::grapheme_indices;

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
            let (hay, needle) = (text.as_bytes(), query.as_bytes());
            let mut matches = Vec::new();
            if let Some(end) = hay.len().checked_sub(needle.len()) {
                let mut i = 0;
                while i <= end {
                    if hay[i..i + needle.len()].eq_ignore_ascii_case(needle) {
                        matches.push(i..i + needle.len());
                        i += needle.len();
                    } else {
                        i += 1;
                    }
                }
            }
            return matches;
        }
        let folder = Folder { turkic: self.turkic, nfd: DecomposingNormalizerBorrowed::new_nfd() };
        let strip = !folder.accented(query);
        let (needle, _) = folder.fold(query, strip);
        if needle.is_empty() {
            return Vec::new();
        }
        let (hay, map) = folder.fold(text, strip);
        let mut matches = Vec::new();
        let mut pos = 0usize;
        let mut last_end = 0usize;
        while let Some(rel) = hay[pos..].find(&needle) {
            let f0 = pos + rel;
            let f1 = f0 + needle.len();
            if let Some((s0, s1, w1)) = resolve_match(&map, f0, f1) {
                if s0 >= last_end {
                    matches.push(s0..s1);
                    last_end = s1;
                }
                pos = w1;
            } else {
                find_kmp(&hay, &needle, &map, f0 + 1, last_end, &mut matches);
                break;
            }
        }
        matches
    }

    /// Whether `text` holds `query` (trimmed); an empty query matches everything.
    pub fn contains(self, text: &str, query: &str) -> bool {
        let query = query.trim();
        if query.is_empty() {
            return true;
        }
        if text.is_ascii() && query.is_ascii() && !self.turkic {
            let needle = query.as_bytes();
            return text.as_bytes().windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle));
        }
        !self.find(text, query).is_empty()
    }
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
/// `O(hay.len() + needle.len())`.
fn find_kmp(
    hay: &str,
    needle: &str,
    map: &[usize],
    start: usize,
    mut last_end: usize,
    matches: &mut Vec<Range<usize>>,
) {
    let bytes = hay.as_bytes();
    let pat = needle.as_bytes();
    let m = pat.len();
    let mut pi = vec![0usize; m];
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
                    matches.push(s0..s1);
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
}

struct Folder {
    turkic: bool,
    nfd: DecomposingNormalizerBorrowed<'static>,
}

impl Folder {
    /// Whether `query` names an accent or a letter that folds to plain Latin (`ł`, `ø`, `æ`):
    /// then the text must have it too. `"İ"` and its NFD form `"I\u{0307}"` stay unaccented so
    /// `"İ"` still folds to plain `'i'`.
    fn accented(&self, query: &str) -> bool {
        if query.is_ascii() {
            return false;
        }
        let mut scratch = String::new();
        for (_, g) in grapheme_indices(query) {
            if g.is_ascii() {
                continue;
            }
            normalize_width_kana(g, &mut scratch);
            let norm = self.nfd.normalize(&scratch);
            let rest = norm.strip_prefix("I\u{0307}").unwrap_or(&norm);
            if rest.chars().any(|c| is_mark(c) || c.to_lowercase().any(|lc| plain_letter(lc).is_some())) {
                return true;
            }
        }
        false
    }

    /// `s` folded, and for each byte of the result (plus one past the end) the source byte where
    /// its grapheme starts, `MID_LIGATURE` at an internal letter boundary of a multi-letter
    /// expansion, or `MID_GRAPHEME` inside a grapheme.
    fn fold(&self, s: &str, strip: bool) -> (String, Vec<usize>) {
        let mut out = String::with_capacity(s.len());
        let mut map = Vec::with_capacity(s.len() + 1);
        let mut scratch = String::new();
        for (at, g) in grapheme_indices(s) {
            if g.len() == 1 {
                let b = g.as_bytes()[0];
                map.push(at);
                if b == b'I' && self.turkic {
                    out.push('ı');
                    map.resize(out.len(), MID_GRAPHEME);
                } else {
                    out.push(b.to_ascii_lowercase() as char);
                }
                continue;
            }
            if g == "\r\n" {
                out.push('\r');
                map.push(at);
                out.push('\n');
                map.push(at + 1);
                continue;
            }
            self.fold_grapheme(at, g, strip, &mut scratch, &mut out, &mut map);
        }
        map.push(s.len());
        (out, map)
    }

    fn fold_grapheme(
        &self,
        at: usize,
        g: &str,
        strip: bool,
        scratch: &mut String,
        out: &mut String,
        map: &mut Vec<usize>,
    ) {
        normalize_width_kana(g, scratch);
        let norm = self.nfd.normalize(scratch);
        let mut first = true;
        let mut has_alpha = false;

        if self.turkic && norm.as_ref() == "I" {
            push_char(out, map, 'ı', at, &mut first);
            return;
        }

        let rest = if let Some(after) = norm.strip_prefix("I\u{0307}") {
            push_char(out, map, 'i', at, &mut first);
            has_alpha = true;
            after
        } else {
            norm.as_ref()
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
