//! `El::isolate`: a run of a static text that keeps its own order whatever text is around it, as
//! HTML's `<bdi>` and CSS's `unicode-bidi: isolate` keep a name, a path or a command whole.
use std::ops::Range;

use super::*;

/// UTF-8 length of each isolate mark (LRI, RLI, FSI and PDI are all three bytes).
const MARK: u32 = 3;

impl El {
    /// Lays bytes `range` of a [`text`](crate::text()) or [`rich`] element out as an
    /// isolate (UAX #9 LRI, RLI or FSI .. PDI): it reads in `dir` (`Auto` from its own first
    /// strong character) and the text around it reads as if it were one neutral character, so
    /// `src/app.ts`, `-v` or `npm install` in an Arabic sentence keeps its own order, and an
    /// Arabic name in an English one doesn't take the punctuation after it. A paragraph's own
    /// direction skips it. The marks draw nothing and copying leaves them out.
    ///
    /// Ranges are authored UTF-8 bytes on char boundaries, as spans and links are; an empty or
    /// out-of-range one, or one that crosses another isolate, is skipped (nest none). A pill
    /// ([`El::pill`]) is an `Auto` isolate unless one is set over it. On a field this does
    /// nothing: a field isolates its own pills.
    ///
    /// ```
    /// # use rune::{Direction, Span, rich};
    /// # let text = "run npm install now";
    /// # let spans: Vec<Span> = Vec::new();
    /// # let code = 4..15;
    /// # let _ =
    /// rich(text, spans).isolate(code.clone(), Direction::Ltr)
    /// # ;
    /// ```
    pub fn isolate(mut self, range: Range<usize>, dir: Direction) -> Self {
        let Some(t) = self.static_text_mut() else { return self };
        let ok = range.start < range.end && range.end <= t.content.len() && t.content.is_char_boundary(range.start) && t.content.is_char_boundary(range.end);
        let (a, b) = (range.start as u32, range.end as u32);
        if !ok || t.cold.isolates.iter().any(|&(s, e, _)| s < b && a < e) {
            return self;
        }
        let at = t.cold.isolates.partition_point(|r| r.0 < a);
        t.cold.isolates.insert(at, (a, b, dir));
        t.clear_shape();
        self
    }
}

impl TextSpec {
    /// Writes each isolate's marks into `content` (its opening mark before it, PDI after), moves
    /// every byte range onto the marked text, and leaves the marks out of copies. Pills without
    /// an isolate over them become `Auto` isolates. Once applied there are none left to apply.
    #[doc(hidden)]
    pub fn apply_isolates(&mut self) {
        if self.redacted {
            return;
        }
        let Some(extra) = self.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.extra.get()) else {
            return;
        };
        let has_unbare_pill = !extra.pills.is_empty() && extra.pills.iter().any(|p| p.bare.is_none());
        if extra.advance_in.is_some() || (extra.isolates.is_empty() && !has_unbare_pill) {
            return;
        }
        let mut isolates = if extra.isolates.is_empty() {
            Vec::new()
        } else {
            std::mem::take(&mut self.cold.isolates)
        };
        // A range that no longer fits the string (a template that took new words) can't slice it.
        let orig = self.content.as_str();
        let len = orig.len() as u32;
        let mut end = 0;
        isolates.retain(|&(a, b, _)| {
            let fits = a >= end && a < b && b <= len
                && orig.is_char_boundary(a as usize)
                && orig.is_char_boundary(b as usize);
            if fits { end = b; }
            fits
        });
        if has_unbare_pill {
            // A text laid out again keeps the marks it has.
            let marked_pill = |p: &crate::text::PillChip| {
                orig[..p.start as usize].ends_with(['\u{2066}', '\u{2067}', '\u{2068}'])
                    && orig[p.end as usize..].starts_with('\u{2069}')
            };
            if let Some(extra) = self.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.extra.get()) {
                for p in extra.pills.iter().filter(|p| p.bare.is_none() && !marked_pill(p)) {
                    if !isolates.iter().any(|&(a, b, _)| a < p.end && p.start < b) {
                        let at = isolates.partition_point(|r| r.0 < p.start);
                        isolates.insert(at, (p.start, p.end, Direction::Auto));
                    }
                }
            }
        }
        if isolates.is_empty() {
            return;
        }
        let marked = Marks(&isolates);
        let mut content = String::with_capacity(orig.len() + (2 * MARK as usize) * isolates.len());
        let mut at = 0;
        for &(a, b, dir) in &isolates {
            content.push_str(&orig[at..a as usize]);
            content.push_str(match dir {
                Direction::Ltr => "\u{2066}",
                Direction::Rtl => "\u{2067}",
                Direction::Auto => "\u{2068}",
            });
            content.push_str(&orig[a as usize..b as usize]);
            content.push_str("\u{2069}");
            at = b as usize;
        }
        content.push_str(&orig[at..]);
        self.remap_byte_ranges(
            |start, end| marked.range(start, end),
            |at| marked.range(at, at).0,
        );
        let rare = &mut *self.cold.rare;
        merge_isolate_marks(&mut rare.uncopied, &isolates);
        if let Some(copy_edit) = rare.extra.get_mut_if_some().and_then(|e| e.copy_edit.as_deref_mut()) {
            for r in &mut copy_edit.isolate_marks {
                *r = marked.range(r.0, r.1);
            }
            merge_isolate_marks(&mut copy_edit.isolate_marks, &isolates);
        }
        self.content = content.into();
        self.clear_shape();
    }
}

/// Inserts each isolate's opening and closing mark byte ranges into a sorted `target` vector in a
/// single `O(N + M)` backward merge, placing each new mark before existing entries with equal start
/// offset (matching repeated `partition_point(|r| r.0 < mark.0)` + `Vec::insert`).
fn merge_isolate_marks(target: &mut Vec<(u32, u32)>, isolates: &[(u32, u32, Direction)]) {
    let add = isolates.len() * 2;
    if add == 0 {
        return;
    }
    let mut old = target.len();
    target.reserve(add);
    if old == 0 {
        for (k, &(a, b, _)) in isolates.iter().enumerate() {
            let before = 2 * MARK * k as u32;
            target.push((a + before, a + before + MARK));
            target.push((b + before + MARK, b + before + 2 * MARK));
        }
        return;
    }
    let mut write = old + add;
    target.resize(write, (0, 0));
    for (k, &(a, b, _)) in isolates.iter().enumerate().rev() {
        // Each mark sits after the marks of the isolates before this one.
        let before = 2 * MARK * k as u32;
        let close = (b + before + MARK, b + before + 2 * MARK);
        while old > 0 && target[old - 1].0 >= close.0 {
            old -= 1;
            write -= 1;
            target[write] = target[old];
        }
        write -= 1;
        target[write] = close;
        let open = (a + before, a + before + MARK);
        while old > 0 && target[old - 1].0 >= open.0 {
            old -= 1;
            write -= 1;
            target[write] = target[old];
        }
        write -= 1;
        target[write] = open;
    }
    debug_assert_eq!(old, write);
}

/// The sorted, disjoint isolates whose marks a text now holds, to move byte ranges with.
struct Marks<'a>(&'a [(u32, u32, Direction)]);

impl Marks<'_> {
    /// Authored range `start..end` in the marked text. A range inside an isolate stays inside
    /// its marks; one that holds an isolate's end holds its PDI, and one that starts at an
    /// isolate's start without ending inside it starts before the opening mark.
    #[inline(always)]
    fn range(&self, start: u32, end: u32) -> (u32, u32) {
        match self.0 {
            [] => (start, end.max(start)),
            &[(a, b, _)] => {
                let within = a <= start && end <= b;
                let s_marks = u32::from(a < start || (within && a == start)) + u32::from(b <= start);
                let e_marks = u32::from(a < end) + u32::from(b < end || (!within && b == end));
                let s = start + MARK * s_marks;
                let e = end + MARK * e_marks;
                (s, e.max(s))
            }
            slice if slice.len() <= 4 => {
                let mut within: Option<(u32, u32)> = None;
                let (mut s_marks, mut s_eq_open) = (0u32, 0u32);
                let (mut e_marks, mut e_eq_close) = (0u32, 0u32);
                for &(a, b, _) in slice {
                    if within.is_none() && a <= start && b >= end {
                        within = Some((a, b));
                    }
                    s_marks += u32::from(a < start) + u32::from(b <= start);
                    s_eq_open += u32::from(a == start);
                    e_marks += u32::from(a < end) + u32::from(b < end);
                    e_eq_close += u32::from(b == end);
                }
                if within.is_some_and(|(a, _)| a == start) {
                    s_marks += s_eq_open;
                }
                if within.is_none_or(|(_, b)| b != end) {
                    e_marks += e_eq_close;
                }
                let s = start + MARK * s_marks;
                let e = end + MARK * e_marks;
                (s, e.max(s))
            }
            slice => {
                let shift = |p: u32, open_at_p: bool, close_at_p: bool| {
                    let opens = slice.partition_point(|r| r.0 < p || (open_at_p && r.0 == p)) as u32;
                    let closes = slice.partition_point(|r| r.1 < p || (close_at_p && r.1 == p)) as u32;
                    p + MARK * (opens + closes)
                };
                // `slice` is sorted non-decreasing in both `r.0` and `r.1`, so the first isolate with
                // `r.1 >= end` is the first (and only earliest) candidate with `r.0 <= start && end <= r.1`.
                let within = slice.get(slice.partition_point(|r| r.1 < end)).filter(|r| r.0 <= start);
                // A start at an isolate's start is inside it only when the range ends inside it; a
                // start at an isolate's end is past its PDI.
                let s = shift(start, within.is_some_and(|r| r.0 == start), true);
                // An end at an isolate's end takes its PDI unless the range lies inside the isolate; an
                // end at an isolate's start stops before its opening mark.
                let e = shift(end, false, within.is_none_or(|r| r.1 != end));
                (s, e.max(s))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference_range(isolates: &[(u32, u32, Direction)], start: u32, end: u32) -> (u32, u32) {
        let shift = |p: u32, open_at_p: bool, close_at_p: bool| {
            let opens = isolates.iter().filter(|r| r.0 < p || (open_at_p && r.0 == p)).count() as u32;
            let closes = isolates.iter().filter(|r| r.1 < p || (close_at_p && r.1 == p)).count() as u32;
            p + MARK * (opens + closes)
        };
        let within = isolates.iter().find(|r| r.0 <= start && end <= r.1);
        let s = shift(start, within.is_some_and(|r| r.0 == start), true);
        let e = shift(end, false, within.is_none_or(|r| r.1 != end));
        (s, e.max(s))
    }

    #[test]
    fn marks_range_matches_linear_scan() {
        let cases: &[&[(u32, u32, Direction)]] = &[
            &[],
            &[(0, 0, Direction::Auto)],
            &[(2, 5, Direction::Ltr)],
            &[(0, 3, Direction::Ltr), (3, 6, Direction::Rtl)],
            &[(1, 3, Direction::Ltr), (5, 7, Direction::Auto), (8, 10, Direction::Rtl)],
            &[(0, 0, Direction::Auto), (0, 4, Direction::Ltr), (4, 4, Direction::Auto)],
            &[(0, 2, Direction::Ltr), (2, 4, Direction::Rtl), (6, 8, Direction::Auto), (8, 10, Direction::Ltr)],
            &[
                (0, 1, Direction::Ltr),
                (2, 3, Direction::Rtl),
                (4, 5, Direction::Auto),
                (6, 7, Direction::Ltr),
                (8, 10, Direction::Rtl),
            ],
        ];
        for &isolates in cases {
            let marks = Marks(isolates);
            for start in 0..=11 {
                for end in 0..=11 {
                    assert_eq!(
                        marks.range(start, end),
                        reference_range(isolates, start, end),
                        "isolates={isolates:?} range={start}..{end}",
                    );
                }
            }
        }
    }

    #[test]
    fn merge_isolate_marks_matches_partition_point_insert() {
        let isolate_sets: &[&[(u32, u32, Direction)]] = &[
            &[],
            &[(2, 5, Direction::Ltr)],
            &[(0, 3, Direction::Ltr), (3, 6, Direction::Rtl)],
            &[(1, 4, Direction::Ltr), (7, 9, Direction::Auto), (10, 12, Direction::Rtl)],
        ];
        let existing_sets: &[&[(u32, u32)]] = &[
            &[],
            &[(0, 1)],
            &[(30, 35)],
            &[(0, 1), (2, 2), (2, 9), (8, 10), (30, 35)],
            &[(3, 6), (6, 9), (9, 12), (12, 15)],
        ];
        for &isolates in isolate_sets {
            for &existing in existing_sets {
                let mut got = existing.to_vec();
                merge_isolate_marks(&mut got, isolates);
                let mut want = existing.to_vec();
                for (k, &(a, b, _)) in isolates.iter().enumerate() {
                    let before = 2 * MARK * k as u32;
                    let open = (a + before, a + before + MARK);
                    let close = (b + before + MARK, b + before + 2 * MARK);
                    let at = want.partition_point(|r| r.0 < open.0);
                    want.insert(at, open);
                    let at = want.partition_point(|r| r.0 < close.0);
                    want.insert(at, close);
                }
                assert_eq!(got, want, "isolates={isolates:?} existing={existing:?}");
            }
        }
    }
}
