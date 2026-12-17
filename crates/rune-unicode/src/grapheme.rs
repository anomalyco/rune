//! Zero-allocation UAX #29 extended grapheme cluster segmentation (`GB1..GB999`,
//! including `GB9c` `Indic_Conjunct_Break` and `GB11` `Extended_Pictographic`)
//! and local-context random-access cursor stepping.

use crate::{CharProps, GraphemeClusterBreak as Gcb, IndicConjunctBreak as Incb, lookup};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExtPictState {
    None,
    Seen,
    SeenZwj,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IncbState {
    None,
    Consonant,
    Linker,
}

#[derive(Clone, Copy, Debug)]
struct ClusterState {
    prev: Gcb,
    ri_odd: bool,
    ext_pict: ExtPictState,
    incb: IncbState,
}

impl ClusterState {
    #[inline]
    const fn from_first(props: CharProps) -> Self {
        let gcb = props.grapheme_cluster_break();
        let ext_pict = if props.is_extended_pictographic() {
            ExtPictState::Seen
        } else {
            ExtPictState::None
        };
        let incb = match props.indic_conjunct_break() {
            Incb::Consonant => IncbState::Consonant,
            Incb::None | Incb::Extend | Incb::Linker => IncbState::None,
        };
        Self {
            prev: gcb,
            ri_odd: matches!(gcb, Gcb::RegionalIndicator),
            ext_pict,
            incb,
        }
    }

    /// Evaluates `GB3..GB999` between the previous scalar and `next`, then advances state.
    /// Returns `true` when there is a grapheme cluster boundary before `next`.
    #[inline]
    fn step(&mut self, next: CharProps) -> bool {
        let prev = self.prev;
        let gcb = next.grapheme_cluster_break();
        let next_ep = next.is_extended_pictographic();
        let next_incb = next.indic_conjunct_break();

        let is_break = if prev == Gcb::CR && gcb == Gcb::LF {
            false // GB3
        } else if matches!(prev, Gcb::Control | Gcb::CR | Gcb::LF)
            || matches!(gcb, Gcb::Control | Gcb::CR | Gcb::LF)
        {
            true // GB4, GB5
        } else {
            // GB6..GB13 suppress breaks; GB999 breaks otherwise.
            !((prev == Gcb::L && matches!(gcb, Gcb::L | Gcb::V | Gcb::LV | Gcb::LVT))
                || (matches!(prev, Gcb::LV | Gcb::V) && matches!(gcb, Gcb::V | Gcb::T))
                || (matches!(prev, Gcb::LVT | Gcb::T) && gcb == Gcb::T)
                || matches!(gcb, Gcb::Extend | Gcb::ZWJ | Gcb::SpacingMark)
                || prev == Gcb::Prepend
                || (self.incb == IncbState::Linker && next_incb == Incb::Consonant)
                || (self.ext_pict == ExtPictState::SeenZwj && next_ep)
                || (gcb == Gcb::RegionalIndicator && self.ri_odd))
        };

        self.prev = gcb;
        self.ri_odd = gcb == Gcb::RegionalIndicator && !self.ri_odd;
        self.ext_pict = if next_ep {
            ExtPictState::Seen
        } else {
            match (self.ext_pict, gcb) {
                (ExtPictState::Seen, Gcb::Extend) => ExtPictState::Seen,
                (ExtPictState::Seen, Gcb::ZWJ) => ExtPictState::SeenZwj,
                _ => ExtPictState::None,
            }
        };
        self.incb = match next_incb {
            Incb::Consonant => IncbState::Consonant,
            Incb::Linker => match self.incb {
                IncbState::Consonant | IncbState::Linker => IncbState::Linker,
                IncbState::None => IncbState::None,
            },
            Incb::Extend => self.incb,
            Incb::None => IncbState::None,
        };
        is_break
    }
}

#[derive(Clone, Debug)]
enum Phase<'a> {
    Start(&'a str),
    Scanning {
        chars: core::str::CharIndices<'a>,
        state: ClusterState,
        len: usize,
    },
    Done,
}

/// Iterator over UAX #29 extended grapheme cluster boundary byte offsets (`0..=text.len()`).
///
/// Matches ICU4X's convention: yields `0` once for an empty string.
#[derive(Clone, Debug)]
pub struct GraphemeBoundaries<'a> {
    phase: Phase<'a>,
}

impl<'a> Iterator for GraphemeBoundaries<'a> {
    type Item = usize;

    #[inline]
    fn next(&mut self) -> Option<usize> {
        match &mut self.phase {
            Phase::Start(text) => {
                let s = *text;
                let mut chars = s.char_indices();
                self.phase = match chars.next() {
                    Some((_, first)) => Phase::Scanning {
                        chars,
                        state: ClusterState::from_first(lookup(first)),
                        len: s.len(),
                    },
                    None => Phase::Done,
                };
                Some(0)
            }
            Phase::Scanning { chars, state, len } => {
                for (pos, ch) in chars.by_ref() {
                    if state.step(lookup(ch)) {
                        return Some(pos);
                    }
                }
                let end = *len;
                self.phase = Phase::Done;
                Some(end)
            }
            Phase::Done => None,
        }
    }
}

/// Iterator over `(byte_offset, cluster)` pairs for each extended grapheme cluster.
#[derive(Clone, Debug)]
pub struct GraphemeIndices<'a> {
    text: &'a str,
    iter: GraphemeBoundaries<'a>,
    prev: usize,
}

impl<'a> Iterator for GraphemeIndices<'a> {
    type Item = (usize, &'a str);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let end = self.iter.next()?;
        let start = self.prev;
        self.prev = end;
        Some((start, &self.text[start..end]))
    }
}

/// Iterator over extended grapheme cluster `&str` slices.
#[derive(Clone, Debug)]
pub struct Graphemes<'a>(GraphemeIndices<'a>);

impl<'a> Iterator for Graphemes<'a> {
    type Item = &'a str;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.0.next().map(|(_, g)| g)
    }
}

/// Returns an iterator over extended grapheme cluster boundary byte offsets (`0..=text.len()`).
#[inline]
pub fn grapheme_boundaries(text: &str) -> GraphemeBoundaries<'_> {
    GraphemeBoundaries {
        phase: Phase::Start(text),
    }
}

/// Returns an iterator over `(byte_offset, cluster)` pairs for `text`.
#[inline]
pub fn grapheme_indices(text: &str) -> GraphemeIndices<'_> {
    let mut iter = grapheme_boundaries(text);
    let _ = iter.next();
    GraphemeIndices {
        text,
        iter,
        prev: 0,
    }
}

/// Returns an iterator over extended grapheme cluster slices in `text`.
#[inline]
pub fn graphemes(text: &str) -> Graphemes<'_> {
    Graphemes(grapheme_indices(text))
}

#[inline]
const fn is_safe_grapheme_break_between(left: char, right: char) -> bool {
    if left.is_ascii() && right.is_ascii() {
        return !(left == '\r' && right == '\n');
    }
    let lp = lookup(left);
    let rp = lookup(right);
    let gl = lp.grapheme_cluster_break();
    let gr = rp.grapheme_cluster_break();

    if matches!(gl, Gcb::Control | Gcb::LF) || (matches!(gl, Gcb::CR) && !matches!(gr, Gcb::LF)) {
        return true;
    }
    if matches!(gr, Gcb::Control | Gcb::CR) || (matches!(gr, Gcb::LF) && !matches!(gl, Gcb::CR)) {
        return true;
    }
    match gr {
        Gcb::L | Gcb::LV | Gcb::LVT => matches!(
            gl,
            Gcb::Other | Gcb::Extend | Gcb::SpacingMark | Gcb::LV | Gcb::LVT | Gcb::V | Gcb::T
        ),
        Gcb::Other => match gl {
            Gcb::Other | Gcb::LV | Gcb::LVT | Gcb::V | Gcb::T => true,
            Gcb::Extend | Gcb::SpacingMark => !matches!(rp.indic_conjunct_break(), Incb::Consonant),
            _ => false,
        },
        _ => false,
    }
}

fn local_context_start(text: &str, pos: usize) -> usize {
    let mut rev = text[..pos].char_indices().rev();
    let Some((mut right_idx, mut right_ch)) = rev.next() else {
        return 0;
    };
    for (left_idx, left_ch) in rev {
        if is_safe_grapheme_break_between(left_ch, right_ch) {
            return right_idx;
        }
        right_idx = left_idx;
        right_ch = left_ch;
    }
    0
}

fn local_context_end(text: &str, pos: usize) -> usize {
    let mut iter = text[pos..].char_indices();
    let Some((_, mut left_ch)) = iter.next() else {
        return text.len();
    };
    for (rel, right_ch) in iter {
        if is_safe_grapheme_break_between(left_ch, right_ch) {
            return pos + rel;
        }
        left_ch = right_ch;
    }
    text.len()
}

/// Largest extended grapheme cluster boundary strictly less than `at` (clamped to
/// `text.len()`), or `0` when `at == 0`.
///
/// Runs in `O(1)` on ASCII and independent clusters, and `O(cluster_len)` worst-case on
/// unbroken `Regional_Indicator`, `ZWJ`, or `InCB` Indic conjunct chains lacking an
/// unconditional safe-break anchor. Callers performing repeated sequential cursor movement
/// should iterate with [`grapheme_indices`] or [`grapheme_boundaries`] instead.
pub fn prev_grapheme_boundary(text: &str, at: usize) -> usize {
    let raw_at = at.min(text.len());
    if raw_at == 0 {
        return 0;
    }
    let bytes = text.as_bytes();
    if raw_at >= 2 && bytes[raw_at - 2] < 0x80 && bytes[raw_at - 1] < 0x80 {
        return if bytes[raw_at - 2] == b'\r' && bytes[raw_at - 1] == b'\n' {
            raw_at - 2
        } else {
            raw_at - 1
        };
    }
    if raw_at == 1 && bytes[0] < 0x80 {
        return 0;
    }
    let at_floor = text.floor_char_boundary(raw_at);
    let start = local_context_start(text, at_floor);
    let end = if at_floor < text.len() {
        local_context_end(text, at_floor)
    } else {
        text.len()
    };
    let mut prev = start;
    for b in grapheme_boundaries(&text[start..end]) {
        let abs = start + b;
        if abs >= raw_at {
            break;
        }
        prev = abs;
    }
    prev
}

/// First extended grapheme cluster boundary strictly greater than `at`, or `text.len()`.
///
/// Runs in `O(1)` on ASCII and independent clusters, and `O(cluster_len)` worst-case on
/// unbroken `Regional_Indicator`, `ZWJ`, or `InCB` Indic conjunct chains. Callers performing
/// repeated sequential cursor movement should use [`grapheme_indices`] or [`grapheme_boundaries`].
pub fn next_grapheme_boundary(text: &str, at: usize) -> usize {
    let raw_at = at.min(text.len());
    if raw_at >= text.len() {
        return text.len();
    }
    let at_floor = text.floor_char_boundary(raw_at);
    let bytes = text.as_bytes();
    if bytes[at_floor] < 0x80 {
        if bytes[at_floor] == b'\r' && bytes.get(at_floor + 1) == Some(&b'\n') {
            return at_floor + 2;
        }
        if bytes.get(at_floor + 1).is_none_or(|&b| b < 0x80) {
            return at_floor + 1;
        }
    }
    let start = local_context_start(text, at_floor);
    let end = local_context_end(text, at_floor);
    for b in grapheme_boundaries(&text[start..end]) {
        let abs = start + b;
        if abs > raw_at {
            return abs;
        }
    }
    end
}

/// First extended grapheme cluster boundary at or after `at`.
///
/// Runs in `O(1)` on ASCII and independent clusters, and `O(cluster_len)` worst-case on
/// unbroken `Regional_Indicator`, `ZWJ`, or `InCB` Indic conjunct chains. Callers performing
/// repeated sequential cursor movement should use [`grapheme_indices`] or [`grapheme_boundaries`].
pub fn ceil_grapheme_boundary(text: &str, at: usize) -> usize {
    let at = text.ceil_char_boundary(at.min(text.len()));
    if at == 0 || at >= text.len() {
        return at;
    }
    let bytes = text.as_bytes();
    if bytes[at - 1] < 0x80 && bytes[at] < 0x80 {
        return if bytes[at - 1] == b'\r' && bytes[at] == b'\n' {
            at + 1
        } else {
            at
        };
    }
    let start = local_context_start(text, at);
    let end = local_context_end(text, at);
    for b in grapheme_boundaries(&text[start..end]) {
        let abs = start + b;
        if abs >= at {
            return abs;
        }
    }
    end
}

/// Last extended grapheme cluster boundary at or before `at`.
///
/// Runs in `O(1)` on ASCII and independent clusters, and `O(cluster_len)` worst-case on
/// unbroken `Regional_Indicator`, `ZWJ`, or `InCB` Indic conjunct chains. Callers performing
/// repeated sequential cursor movement should use [`grapheme_indices`] or [`grapheme_boundaries`].
pub fn floor_grapheme_boundary(text: &str, at: usize) -> usize {
    let at = text.floor_char_boundary(at.min(text.len()));
    if at == 0 || at >= text.len() {
        return at;
    }
    let bytes = text.as_bytes();
    if bytes[at - 1] < 0x80 && bytes[at] < 0x80 {
        return if bytes[at - 1] == b'\r' && bytes[at] == b'\n' {
            at - 1
        } else {
            at
        };
    }
    let start = local_context_start(text, at);
    let end = local_context_end(text, at);
    let mut prev = start;
    for b in grapheme_boundaries(&text[start..end]) {
        let abs = start + b;
        if abs > at {
            break;
        }
        prev = abs;
    }
    prev
}
