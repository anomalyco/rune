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
        if !ok || t.cold.isolates_slice().iter().any(|&(s, e, _)| s < b && a < e) {
            return self;
        }
        let isolates = t.cold.isolates.get_or_insert_with(|| Box::new(Vec::new()));
        let at = isolates.partition_point(|r| r.0 < a);
        isolates.insert(at, (a, b, dir));
        t.clear_shape();
        self
    }
}

fn collect_isolates(
    content: &str,
    raw_isolates: &[(u32, u32, Direction)],
    pills: &[crate::text::PillChip],
) -> rune_core::SmallVec<(u32, u32, Direction), 4> {
    let mut isolates = rune_core::SmallVec::<(u32, u32, Direction), 4>::new();
    // A range that no longer fits the string (a template that took new words) can't slice it.
    let len = content.len() as u32;
    let mut end = 0;
    for &(a, b, dir) in raw_isolates {
        if a >= end
            && a < b
            && b <= len
            && content.is_char_boundary(a as usize)
            && content.is_char_boundary(b as usize)
        {
            end = b;
            isolates.push((a, b, dir));
        }
    }
    if !pills.is_empty() {
        // A text laid out again keeps the marks it has.
        let marked_pill = |p: &crate::text::PillChip| {
            content[..p.start as usize].ends_with(['\u{2066}', '\u{2067}', '\u{2068}'])
                && content[p.end as usize..].starts_with('\u{2069}')
        };
        for p in pills.iter().filter(|p| p.bare.is_none() && !marked_pill(p)) {
            if !isolates.as_slice().iter().any(|&(a, b, _)| a < p.end && p.start < b) {
                let at = isolates.as_slice().partition_point(|r| r.0 < p.start);
                isolates.insert(at, (p.start, p.end, Direction::Auto));
            }
        }
    }
    isolates
}

#[allow(clippy::single_char_add_str)]
fn build_marked_content(src: &str, isolates: &[(u32, u32, Direction)]) -> String {
    let mut content = String::with_capacity(src.len() + (2 * MARK as usize) * isolates.len());
    let mut at = 0;
    for &(a, b, dir) in isolates {
        content.push_str(&src[at..a as usize]);
        content.push_str(match dir {
            Direction::Ltr => "\u{2066}",
            Direction::Rtl => "\u{2067}",
            Direction::Auto => "\u{2068}",
        });
        content.push_str(&src[a as usize..b as usize]);
        content.push_str("\u{2069}");
        at = b as usize;
    }
    content.push_str(&src[at..]);
    content
}

#[inline]
fn isolate_mark_at(isolates: &[(u32, u32, Direction)], idx: usize) -> (u32, u32) {
    let k = idx >> 1;
    let (a, b, _) = isolates[k];
    // Each mark sits after the marks of the isolates before this one.
    let before = 2 * MARK * k as u32;
    if idx & 1 == 0 {
        (a + before, a + before + MARK)
    } else {
        (b + before + MARK, b + before + 2 * MARK)
    }
}

/// Merges the `2 * isolates.len()` strictly increasing isolate mark ranges into a sorted `target`
/// in place in `O(target.len() + isolates.len())`, placing new marks before equal-start existing
/// entries to match repeated `partition_point(|r| r.0 < mark.0)` insertions.
fn merge_isolate_marks(target: &mut Vec<(u32, u32)>, isolates: &[(u32, u32, Direction)]) {
    let add = isolates.len() * 2;
    if add == 0 {
        return;
    }
    let old = target.len();
    if old == 0 {
        target.reserve_exact(add);
        for (k, &(a, b, _)) in isolates.iter().enumerate() {
            let before = 2 * MARK * k as u32;
            target.push((a + before, a + before + MARK));
            target.push((b + before + MARK, b + before + 2 * MARK));
        }
        return;
    }
    target.reserve_exact(add);
    target.resize(old + add, (0, 0));
    let mut oi = old;
    let mut ni = add;
    let mut wi = old + add;
    while ni > 0 && oi > 0 {
        let existing = target[oi - 1];
        let mark = isolate_mark_at(isolates, ni - 1);
        wi -= 1;
        if existing.0 >= mark.0 {
            target[wi] = existing;
            oi -= 1;
        } else {
            target[wi] = mark;
            ni -= 1;
        }
    }
    while ni > 0 {
        ni -= 1;
        wi -= 1;
        target[wi] = isolate_mark_at(isolates, ni);
    }
}

#[inline]
fn shrink_vec<T>(v: &mut Vec<T>) {
    if v.capacity() > v.len() {
        v.shrink_to_fit();
    }
}

impl TextSpec {
    /// Whether this non-redacted static text carries raw isolates or non-bare pills that can fold
    /// a deferred direction update directly into [`Self::apply_isolates_shared`].
    #[inline]
    #[doc(hidden)] pub fn has_pending_isolates(&self) -> bool {
        !self.redacted
            && self.cold.get().is_some_and(|c| {
                let extra = c.rare.get().and_then(|r| r.extra.get());
                let extra_ok = extra.is_none_or(|e| {
                    e.advance_in.is_none()
                        && e.positioned.is_none()
                        && e.live.is_none()
                        && e.text_path.is_none()
                });
                extra_ok
                    && (!c.isolates_slice().is_empty()
                        || extra.is_some_and(|e| e.pills.iter().any(|p| p.bare.is_none())))
            })
    }

    /// Whether this non-input, non-secure text can have its pending raw `isolates` folded eagerly
    /// at memo seal time without changing flatten semantics.
    #[inline]
    pub(crate) fn can_seal_isolates(&self) -> bool {
        if self.redacted || self.has_display_projection() {
            return false;
        }
        let Some(cold) = self.cold.get() else {
            return false;
        };
        if cold.isolates_slice().is_empty() {
            return false;
        }
        cold.rare.get().and_then(|r| r.extra.get()).is_none_or(|e| {
            e.live.is_none()
                && e.advance_in.is_none()
                && e.positioned.is_none()
                && e.text_path.is_none()
                && e.rings.is_empty()
                && e.pills.iter().all(|p| p.bare.is_some())
                && e.copy_edit.is_none()
        })
    }

    /// Normalizes and tightens a memo-owned `TextSpec` slot during `Built::new` sealing:
    /// pre-applies explicit in-memo `Ltr`/`Rtl` direction, folds eligible pending `isolates`
    /// while uniquely owned (before `key_shape` so isolated texts prekey too), prekeys plain text
    /// at `scale`, and trims doubling slack on uniquely owned containers.
    pub(crate) fn seal_for_memo(
        slot: &mut crate::cold::SharedBox<TextSpec>,
        scale: f32,
        is_input: bool,
        node_flow: Option<Flow>,
        in_secure: bool,
    ) {
        let unique = slot.strong_count() == 1 && slot.weak_count() == 0;
        if !is_input && !slot.redacted {
            if unique
                && let Some(flow) = node_flow
                && slot.dir() == TextDir::Auto
            {
                slot.set_dir_preserving_shape(TextDir::Fixed(flow));
            }
            if unique && !in_secure && slot.can_seal_isolates() && slot.apply_isolates_inner() {
                slot.flags.set_sealed_isolates(true);
            }
            if !slot.has_display_projection()
                && slot.cold.get().is_none_or(|c| {
                    c.rings.is_empty()
                        && c.isolates_slice().is_empty()
                        && c.pills.iter().all(|p| p.bare.is_some())
                })
                && slot.shape().is_none_or(|s| s.0 != scale.to_bits())
            {
                slot.key_shape(scale);
            }
        }
        if unique {
            let shrink_content = slot.content.capacity() > slot.content.len();
            let shrink_spans = slot.spans.capacity() > slot.spans.len();
            let shrink_rare = slot.cold.strong_count() == 1
                && slot.cold.weak_count() == 0
                && slot.cold.get().is_some_and(|c| {
                    c.rare.strong_count() == 1
                        && c.rare.weak_count() == 0
                        && c.rare.get().is_some_and(|r| {
                            r.span_styles.capacity() > r.span_styles.len()
                                || r.uncopied.capacity() > r.uncopied.len()
                                || r.no_wrap_ranges.capacity() > r.no_wrap_ranges.len()
                        })
                });
            if shrink_content || shrink_spans || shrink_rare {
                let inner: &mut TextSpec = slot;
                if shrink_content {
                    inner.content.shrink_to_fit();
                }
                if shrink_spans {
                    inner.spans.shrink_to_fit();
                }
                if shrink_rare
                    && let Some(r) =
                        inner.cold.get_mut_unique().and_then(|c| c.rare.get_mut_unique())
                {
                    shrink_vec(&mut r.span_styles);
                    shrink_vec(&mut r.uncopied);
                    shrink_vec(&mut r.no_wrap_ranges);
                }
            }
        }
    }

    /// Removes synthetic 3-byte UAX #9 isolate marks (`U+2066..=U+2069`) recorded in `uncopied`
    /// when a memo-sealed text enters an inherited `.secure()` subtree (`in_secure` flipping
    /// `redacted` from `false` to `true`), remapping byte-indexed ranges back onto the unmarked
    /// string before `scrub_redacted_text_cold` runs.
    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn strip_sealed_isolates(&mut self) {
        self.flags.set_sealed_isolates(false);
        let mut marks = rune_core::SmallVec::<(u32, u32), 8>::new();
        {
            let Some(rare) = self.cold.get().and_then(|c| c.rare.get()) else {
                return;
            };
            let s = self.content.as_str();
            let mut prev_end = 0u32;
            for &(a, b) in &rare.uncopied {
                if a >= prev_end
                    && b == a.saturating_add(MARK)
                    && s.get(a as usize..b as usize).is_some_and(|m| {
                        matches!(m, "\u{2066}" | "\u{2067}" | "\u{2068}" | "\u{2069}")
                    })
                {
                    marks.push((a, b));
                    prev_end = b;
                }
            }
        }
        if marks.is_empty() {
            return;
        }
        let slice = marks.as_slice();
        let src = self.content.as_str();
        let mut out = String::with_capacity(src.len() - slice.len() * MARK as usize);
        let mut at = 0usize;
        for &(a, b) in slice {
            out.push_str(&src[at..a as usize]);
            at = b as usize;
        }
        out.push_str(&src[at..]);
        let unmap = |p: u32| -> u32 {
            let mut drop_bytes = 0u32;
            for &(a, b) in slice {
                if p <= a {
                    break;
                }
                drop_bytes += p.min(b) - a;
            }
            p - drop_bytes
        };
        self.remap_byte_ranges(|s, e| (unmap(s), unmap(e)), unmap);
        if let Some(rare) = self.cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some()) {
            rare.uncopied.retain(|&(a, b)| a < b);
        }
        self.content = out.into();
        self.clear_shape();
    }

    /// Applies isolates to a possibly shared [`SharedBox<TextSpec>`](crate::cold::SharedBox),
    /// folding an optional `dir` update in place when uniquely owned or directly into
    /// [`Self::clone_with_isolates`] when shared so `content` and `isolates` are never cloned and
    /// discarded.
    #[doc(hidden)] pub fn apply_isolates_shared(
        slot: &mut crate::cold::SharedBox<TextSpec>,
        dir: Option<TextDir>,
    ) {
        if slot.strong_count() == 1 && slot.weak_count() == 0 {
            if let Some(d) = dir {
                slot.set_dir_preserving_shape(d);
            }
            slot.apply_isolates();
            return;
        }
        if let Some(next) = slot.clone_with_isolates(dir) {
            *slot = crate::cold::SharedBox::new(next);
            return;
        }
        if let Some(d) = dir && slot.dir() != d {
            slot.set_dir_preserving_shape(d);
        }
    }

    /// Builds a cloned [`TextSpec`] with valid isolate/pill marks inserted and optional `dir`
    /// applied, without cloning `self.content` or `TextCold::isolates` and with `uncopied`
    /// pre-sized for the merged marks. Returns `None` without cloning when nothing needs insertion.
    #[doc(hidden)] pub fn clone_with_isolates(&self, dir: Option<TextDir>) -> Option<TextSpec> {
        if self.redacted {
            return None;
        }
        let cold = self.cold.get()?;
        let rare = cold.rare.get();
        let extra = rare.and_then(|r| r.extra.get());
        if extra.is_some_and(|e| e.advance_in.is_some()) {
            return None;
        }
        let raw_isolates = cold.isolates_slice();
        let pills: &[crate::text::PillChip] = extra.map_or(&[], |e| e.pills.as_slice());
        if raw_isolates.is_empty() && pills.iter().all(|p| p.bare.is_some()) {
            return None;
        }
        let isolates = collect_isolates(self.content.as_str(), raw_isolates, pills);
        if isolates.is_empty() {
            return None;
        }
        let slice = isolates.as_slice();
        let content = build_marked_content(self.content.as_str(), slice);
        let marked = Marks(slice);
        let next_extra = if let Some(extra) = extra {
            let mut ex = extra.clone();
            if let Some(ce) = ex.copy_edit.as_deref_mut() {
                for r in &mut ce.isolate_marks {
                    *r = marked.range(r.0, r.1);
                }
                merge_isolate_marks(&mut ce.isolate_marks, slice);
            }
            crate::cold::Cold::from_owned(ex)
        } else {
            crate::cold::Cold::NONE
        };
        let next_rare = if let Some(rare) = rare {
            let TextRare {
                extra: _,
                links,
                on_link,
                on_link_secondary,
                uncopied,
                no_wrap_ranges,
                span_styles,
                highlights,
            } = rare;
            let mut next_uncopied = Vec::with_capacity(uncopied.len() + slice.len() * 2);
            next_uncopied.extend_from_slice(uncopied);
            TextRare {
                extra: next_extra,
                links: links.clone(),
                on_link: on_link.clone(),
                on_link_secondary: on_link_secondary.clone(),
                uncopied: next_uncopied,
                no_wrap_ranges: no_wrap_ranges.clone(),
                span_styles: span_styles.clone(),
                highlights: highlights.clone(),
            }
        } else {
            TextRare {
                uncopied: Vec::with_capacity(slice.len() * 2),
                ..<TextRare as crate::cold::Empty>::EMPTY.clone()
            }
        };
        let TextCold {
            rare: _,
            selection,
            copy_prefix,
            span_radius,
            text_indent,
            fade_em,
            copy_breaks,
            align_y,
            mono_tab_columns,
            secure_revealed,
            secure_concealed,
            no_drag_selection,
            lang,
            isolates: _,
        } = cold;
        let next_cold = TextCold {
            rare: crate::cold::Cold::from_owned(next_rare),
            selection: *selection,
            copy_prefix: copy_prefix.clone(),
            span_radius: *span_radius,
            text_indent: *text_indent,
            fade_em: *fade_em,
            copy_breaks: *copy_breaks,
            align_y: *align_y,
            mono_tab_columns: *mono_tab_columns,
            secure_revealed: *secure_revealed,
            secure_concealed: *secure_concealed,
            no_drag_selection: *no_drag_selection,
            lang: *lang,
            isolates: None,
        };
        let Self {
            content: _,
            spans,
            style_ref,
            cold: _,
            shape_key: _,
            color,
            shape_scale: _,
            reveal,
            max_lines,
            flags,
            align,
            wrap,
            truncate,
            truncate_fade,
            justify,
            selectable,
            redacted,
            exact_lines,
            by_line,
            reveal_unit,
        } = self;
        let mut next_flags = *flags;
        next_flags.set(TextFlags::SHAPE_KEYED, false);
        if let Some(d) = dir {
            next_flags.set_dir(d);
        }
        let mut next = TextSpec {
            content: content.into(),
            spans: spans.clone(),
            style_ref: style_ref.clone(),
            cold: crate::cold::Cold::from_owned(next_cold),
            shape_key: 0,
            color: *color,
            shape_scale: 0,
            reveal: *reveal,
            max_lines: *max_lines,
            flags: next_flags,
            align: *align,
            wrap: *wrap,
            truncate: *truncate,
            truncate_fade: *truncate_fade,
            justify: *justify,
            selectable: *selectable,
            redacted: *redacted,
            exact_lines: *exact_lines,
            by_line: *by_line,
            reveal_unit: *reveal_unit,
        };
        next.remap_byte_ranges(
            |start, end| marked.range(start, end),
            |at| marked.range(at, at).0,
        );
        if let Some(r) = next.cold.get_mut_unique().and_then(|c| c.rare.get_mut_unique()) {
            merge_isolate_marks(&mut r.uncopied, slice);
        }
        Some(next)
    }

    /// Writes each isolate's marks into `content` (its opening mark before it, PDI after), moves
    /// every byte range onto the marked text, and leaves the marks out of copies. Pills without
    /// an isolate over them become `Auto` isolates. Once applied there are none left to apply.
    #[doc(hidden)] pub fn apply_isolates(&mut self) {
        let _ = self.apply_isolates_inner();
    }

    fn apply_isolates_inner(&mut self) -> bool {
        if self.redacted {
            return false;
        }
        let Some(cold) = self.cold.get() else {
            return false;
        };
        let extra = cold.rare.get().and_then(|r| r.extra.get());
        if extra.is_some_and(|e| e.advance_in.is_some()) {
            return false;
        }
        let had_box = cold.isolates.is_some();
        let raw_isolates = cold.isolates_slice();
        let pills: &[crate::text::PillChip] = extra.map_or(&[], |e| e.pills.as_slice());
        if raw_isolates.is_empty() && pills.iter().all(|p| p.bare.is_some()) {
            if had_box {
                self.cold.isolates = None;
            }
            return false;
        }
        let isolates = collect_isolates(self.content.as_str(), raw_isolates, pills);
        if isolates.is_empty() {
            if had_box {
                self.cold.isolates = None;
            }
            return false;
        }
        let slice = isolates.as_slice();
        let content = build_marked_content(self.content.as_str(), slice);
        if had_box {
            self.cold.isolates = None;
        }
        let marked = Marks(slice);
        self.remap_byte_ranges(
            |start, end| marked.range(start, end),
            |at| marked.range(at, at).0,
        );
        let rare = &mut *self.cold.rare;
        if let Some(extra) = rare.extra.get_mut_if_some()
            && let Some(copy_edit) = extra.copy_edit.as_deref_mut()
        {
            for r in &mut copy_edit.isolate_marks {
                *r = marked.range(r.0, r.1);
            }
            merge_isolate_marks(&mut copy_edit.isolate_marks, slice);
        }
        merge_isolate_marks(&mut rare.uncopied, slice);
        self.content = content.into();
        self.clear_shape();
        true
    }
}

/// The sorted, disjoint isolates whose marks a text now holds, to move byte ranges with.
struct Marks<'a>(&'a [(u32, u32, Direction)]);

impl Marks<'_> {
    /// Authored range `start..end` in the marked text. A range inside an isolate stays inside
    /// its marks; one that holds an isolate's end holds its PDI, and one that starts at an
    /// isolate's start without ending inside it starts before the opening mark.
    #[inline(always)]
    fn range(&self, start: u32, end: u32) -> (u32, u32) {
        let slice = self.0;
        if slice.is_empty() {
            return (start, end.max(start));
        }
        if slice.len() == 1 {
            let (a, b, _) = slice[0];
            let within = a <= start && end <= b;
            let s_marks =
                u32::from(if within { a <= start } else { a < start }) + u32::from(b <= start);
            let e_marks =
                u32::from(a < end) + u32::from(if within { b < end } else { b <= end });
            let s = start + MARK * s_marks;
            let e = end + MARK * e_marks;
            return (s, e.max(s));
        }
        if slice.len() <= 4 {
            let mut s_marks = 0u32;
            let mut s_eq_open = 0u32;
            let mut e_marks = 0u32;
            let mut e_eq_close = 0u32;
            let mut within_start = false;
            let mut within_end = false;
            let mut found = false;
            for &(a, b, _) in slice {
                s_marks += u32::from(a < start) + u32::from(b <= start);
                s_eq_open += u32::from(a == start);
                e_marks += u32::from(a < end) + u32::from(b < end);
                e_eq_close += u32::from(b == end);
                if !found && a <= start && end <= b {
                    found = true;
                    within_start = a == start;
                    within_end = b == end;
                }
            }
            if within_start {
                s_marks += s_eq_open;
            }
            if !within_end {
                e_marks += e_eq_close;
            }
            let s = start + MARK * s_marks;
            let e = end + MARK * e_marks;
            return (s, e.max(s));
        }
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
            &[(2, 5, Direction::Ltr)],
            &[(0, 3, Direction::Ltr), (3, 6, Direction::Rtl)],
            &[(1, 3, Direction::Ltr), (5, 7, Direction::Auto), (8, 10, Direction::Rtl)],
            &[(0, 0, Direction::Auto)],
            &[(0, 0, Direction::Auto), (0, 4, Direction::Ltr), (4, 4, Direction::Auto)],
            &[
                (0, 0, Direction::Auto),
                (1, 2, Direction::Ltr),
                (4, 6, Direction::Rtl),
                (6, 6, Direction::Auto),
            ],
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
    fn merge_isolate_marks_matches_reference_insert() {
        let isolate_sets: &[&[(u32, u32, Direction)]] = &[
            &[],
            &[(2, 5, Direction::Ltr)],
            &[(0, 0, Direction::Auto), (2, 4, Direction::Rtl)],
            &[(0, 2, Direction::Ltr), (4, 6, Direction::Rtl), (8, 10, Direction::Auto)],
        ];
        let existing_sets: &[&[(u32, u32)]] = &[
            &[],
            &[(0, 1), (2, 3), (5, 7), (14, 15)],
            &[(0, 1), (0, 2), (11, 12), (20, 22), (20, 25)],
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
                assert!(got.windows(2).all(|w| w[0].0 <= w[1].0));
            }
        }
    }

    #[test]
    fn clone_with_isolates_matches_apply_isolates_and_skips_noop_clones() {
        use crate::cold::SharedBox;

        // Empty and out-of-range isolates return `None` without cloning a shared `SharedBox`.
        let mut oob = TextSpec::new(TextStr::from_static("hi"));
        oob.cold.isolates = Some(Box::new(vec![(0, 99, Direction::Ltr)]));
        assert!(oob.clone_with_isolates(None).is_none());
        let shared_oob = SharedBox::new(oob);
        let mut slot_oob = shared_oob.clone();
        TextSpec::apply_isolates_shared(&mut slot_oob, None);
        assert!(SharedBox::ptr_eq(&slot_oob, &shared_oob));

        // Full parity across isolates, non-bare pill, existing uncopied, copy_edit, and dir override.
        let mut base = text("run npm and tag now")
            .isolate(4..7, Direction::Ltr)
            .pill(12..15, crate::el::PillStyle::new())
            .uncopied(0..3)
            .uncopied(16..19)
            .text
            .take()
            .unwrap()
            .into_inner();
        base.cold.copy_edit = Some(Box::new(RichCopySpec {
            edit: crate::edit::TextEdit::new("run npm and tag now"),
            pill_replacements: Vec::new(),
            isolate_marks: vec![(0, 1), (8, 9)],
        }));
        base.key_shape(1.0);

        let mut expected = base.clone();
        expected.set_dir_preserving_shape(TextDir::Fixed(Flow::Rtl));
        expected.apply_isolates();

        let shared = SharedBox::new(base);
        let mut slot = shared.clone();
        TextSpec::apply_isolates_shared(&mut slot, Some(TextDir::Fixed(Flow::Rtl)));
        assert!(!SharedBox::ptr_eq(&slot, &shared));
        assert_eq!(slot.content, expected.content);
        assert_eq!(slot.dir(), expected.dir());
        assert_eq!(slot.shape(), expected.shape());
        assert!(slot.cold.isolates.is_none());
        assert_eq!(slot.cold.uncopied, expected.cold.uncopied);
        assert_eq!(
            slot.cold.pills.iter().map(|p| (p.start, p.end)).collect::<Vec<_>>(),
            expected.cold.pills.iter().map(|p| (p.start, p.end)).collect::<Vec<_>>(),
        );
        assert_eq!(
            slot.cold.copy_edit.as_deref().unwrap().isolate_marks,
            expected.cold.copy_edit.as_deref().unwrap().isolate_marks,
        );

        // Already-marked pills + empty isolates return `None` without cloning.
        let marked_shared = slot.clone();
        assert!(marked_shared.clone_with_isolates(None).is_none());
        TextSpec::apply_isolates_shared(&mut slot, None);
        assert!(SharedBox::ptr_eq(&slot, &marked_shared));
    }
}
