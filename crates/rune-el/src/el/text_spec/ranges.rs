//! String wiping, byte-range extraction, concealment, and text-case remapping on [`TextSpec`].

use rune_core::SmallVec;

use crate::text::{Link, Span};

use super::{SharedSpans, TextCold, TextSpec, TextStr};

type Cut<'a> = (u32, u32, Option<&'a str>);

/// Returns the longest valid UTF-8 prefix of `s` with byte length `<= max_bytes`, and whether
/// at least one byte was omitted.
fn slice_utf8_capped(s: &str, max_bytes: usize) -> (&str, bool) {
    if s.len() <= max_bytes {
        (s, false)
    } else {
        (&s[..s.floor_char_boundary(max_bytes)], true)
    }
}

/// Appends the longest valid UTF-8 prefix of `s` that fits within `max_bytes` total bytes in
/// `out`, returning `true` when at least one byte of `s` was omitted.
pub(super) fn push_str_capped(out: &mut String, s: &str, max_bytes: usize) -> bool {
    let (head, truncated) = slice_utf8_capped(s, max_bytes.saturating_sub(out.len()));
    out.push_str(head);
    truncated
}

/// What [`TextSpec::extract_slice`] reads from a text's bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct Extract {
    /// The authored string, before [`El::text_case`](crate::El::text_case), not the shown one.
    pub authored: bool,
    /// Leaves out [`El::uncopied`](crate::El::uncopied) bytes.
    pub drop_uncopied: bool,
    /// Says a replaced inline image by its `InlineImage::label`, if it has one.
    pub labels: bool,
    /// Applies [`El::a11y_replace`](crate::El::a11y_replace) / [`El::a11y_exclude`](crate::El::a11y_exclude) ranges.
    pub a11y_ranges: bool,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Extract>() == 4);

impl Extract {
    /// Copying: the authored text without its uncopied bytes.
    #[doc(hidden)] pub const COPY: Extract = Extract { authored: true, drop_uncopied: true, labels: false, a11y_ranges: false };
    /// A screen reader: the authored text without its uncopied bytes, images by their labels,
    /// and per-range accessibility replacements/exclusions applied.
    #[doc(hidden)] pub const SPOKEN: Extract = Extract { authored: true, drop_uncopied: true, labels: true, a11y_ranges: true };
    /// An exported page: the authored text (CSS `text-transform` supplies visual casing) without
    /// its uncopied bytes, images by their labels.
    #[doc(hidden)] pub const EXPORT: Extract = Extract { authored: true, drop_uncopied: true, labels: true, a11y_ranges: false };
}

/// Where [`TextSpec::resolved_link_href`] takes an address from for a link with no
/// [`Link::href`](crate::Link::href).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum LinkIds {
    /// Its id, relative paths too: an exported page, where the id is a link beside it.
    Relative,
    /// Its id only when it's a web or mail address (`open_url::check`): HTML that leaves the
    /// app, where an opaque id means nothing.
    Absolute,
}

/// Wipes `s` (its spare capacity included) and frees its allocation, matching `TextEdit`.
#[doc(hidden)] pub fn wipe_string(s: &mut String) {
    drop(crate::edit::Wiped(std::mem::take(s)));
}

/// Wipes every string owned by `links` and clears the list.
#[doc(hidden)] pub fn wipe_links(links: &mut Vec<Link>) {
    for link in links.iter_mut() {
        wipe_string(&mut link.id);
        if let Some(href) = &mut link.href {
            wipe_string(href);
        }
        if let Some(label) = &mut link.label {
            wipe_string(label);
        }
        if let Some(help) = &mut link.help {
            wipe_string(help);
        }
    }
    links.clear();
}

/// Wipes every tooltip string owned by `helps` and clears the list.
fn wipe_text_helps(helps: &mut Vec<crate::el::TextHelp>) {
    for help in helps.iter_mut() {
        wipe_string(&mut help.text);
    }
    helps.clear();
}

/// Sorts accessibility replacement/exclusion ranges stably by `(start, end)`, trims any
/// overlap so every covered byte remains hidden without leaking, drops empty ranges, and merges
/// touching exclusions (`label.is_empty()`) while keeping touching non-empty labels distinct.
#[doc(hidden)] pub fn sort_dedup_a11y_replacements(list: &mut Vec<(u32, u32, String)>) {
    rune_core::sort::sort_by_u64_key_stable(list, |&(s, e, _)| (u64::from(s) << 32) | u64::from(e));
    let mut write = 0usize;
    for read in 0..list.len() {
        let (s, e) = (list[read].0, list[read].1);
        if s >= e {
            continue;
        }
        if write > 0 {
            let prev_end = list[write - 1].1;
            let start = s.max(prev_end);
            if start >= e {
                continue;
            }
            if start == prev_end && list[write - 1].2.is_empty() && list[read].2.is_empty() {
                list[write - 1].1 = e;
                continue;
            }
            list[read].0 = start;
        }
        if write != read {
            list.swap(write, read);
        }
        write += 1;
    }
    list.truncate(write);
}

/// Emits the sub-ranges of `a..b` outside the sorted disjoint prefix `cuts[..rep_count]` into
/// `cuts`.
fn push_uncopied_outside_reps<'a>(
    mut a: u32,
    b: u32,
    rep_count: usize,
    cuts: &mut SmallVec<Cut<'a>, 8>,
) {
    for i in 0..rep_count {
        let (ra, rb, _) = cuts[i];
        if rb <= a { continue; }
        if ra >= b { break; }
        if ra > a {
            cuts.push((a, ra, None));
        }
        a = rb.min(b);
        if a >= b { return; }
    }
    if a < b {
        cuts.push((a, b, None));
    }
}

/// Wipes every replacement string held for static text and clears the list.
pub(super) fn wipe_replacements(replacements: &mut Vec<(u32, u32, String)>) {
    for (_, _, rep) in replacements.iter_mut() {
        wipe_string(rep);
    }
    replacements.clear();
}

/// First index in strictly increasing `cuts` with `cuts[idx] > start` (cursor while sorted, else binary search).
fn first_cut_after(cuts: &[u32], start: u32, prev: &mut u32, cursor: &mut usize, sorted: &mut bool) -> usize {
    if *sorted && start >= *prev {
        let mut lo = *cursor;
        while lo < cuts.len() && cuts[lo] <= start { lo += 1; }
        (*prev, *cursor) = (start, lo);
        return lo;
    }
    *sorted = false;
    cuts.partition_point(|&p| p <= start)
}

/// Splits `spans` at ring endpoints (and drops/normalizes empty/inverted spans to match) while
/// leaving `spans` untouched so `ColorShared` and shared slices stay zero-copy when no cut splits a span.
fn split_spans_at_rings(spans: &mut SharedSpans, rings: &[(u32, u32, crate::Color, f32)]) {
    if spans.is_empty() || rings.is_empty() { return; }
    let mut buf: SmallVec<u32, 16> = SmallVec::with_capacity(rings.len().saturating_mul(2));
    for &(a, b, _, _) in rings { buf.push(a); buf.push(b); }
    let slice = buf.as_mut_slice();
    rune_core::sort::sort_u32(slice);
    let mut write = 1usize;
    for read in 1..slice.len() {
        let p = slice[read];
        if p != slice[write - 1] { slice[write] = p; write += 1; }
    }
    let cuts = &slice[..write];
    let (full, colors) = match spans.as_color_spans() {
        Some(c) => (&[][..], c),
        None => (spans.as_slice(), &[][..]),
    };
    let (mut prev, mut cursor, mut sorted) = (0u32, 0usize, true);
    if !full.iter().map(|s| (s.start, s.end)).chain(colors.iter().map(|s| (s.start, s.end))).any(|(s, e)| {
        s >= e || cuts.get(first_cut_after(cuts, s, &mut prev, &mut cursor, &mut sorted)).is_some_and(|&p| p < e)
    }) { return; }
    let mut out: Vec<Span> = Vec::with_capacity(spans.len());
    (prev, cursor, sorted) = (0, 0, true);
    for span in spans.iter_spans() {
        let (start, end, mut base) = (span.start, span.end, span.into_owned());
        if start >= end {
            if start > end { (base.start, base.end) = (end, start); out.push(base); }
            continue;
        }
        let mut cur = start;
        for &p in &cuts[first_cut_after(cuts, start, &mut prev, &mut cursor, &mut sorted)..] {
            if p >= end { break; }
            out.push(Span { start: cur, end: p, ..base.clone() });
            cur = p;
        }
        base.start = cur; out.push(base);
    }
    *spans = SharedSpans::from_vec(out);
}

impl Drop for TextSpec {
    #[inline]
    fn drop(&mut self) {
        if self.redacted {
            self.wipe_redacted();
        }
    }
}

impl TextSpec {
    /// Zeroizes the shown string (spare capacity included) and shows `content` instead.
    #[doc(hidden)] pub fn replace_content(&mut self, mut content: TextStr) {
        self.content.wipe();
        if self.redacted {
            content.materialize_owned();
        }
        self.content = content;
        self.set_input_plain_content(false);
        self.flags.set_sealed_isolates(false);
        if let Some(cold) = self.cold.get_mut_if_some() {
            cold.secure_concealed = false;
        }
        if let Some(mut src) = self.take_source() && self.redacted { wipe_string(&mut src.text); }
        self.clear_shape();
    }

    /// Re-resolves each `El::inline` box offset from its authored anchor against the new live
    /// `content`: a box placed at the end of a non-empty placeholder (`trailing`) stays at
    /// `content.len()`; any other offset stays at its authored byte clamped down to the nearest
    /// UTF-8 char boundary in `content`.
    #[doc(hidden)] pub fn remap_inline_boxes_for_live(&mut self) {
        if self.cold.inline_boxes.is_empty() {
            return;
        }
        let len = self.content.len();
        let cold = &mut *self.cold.rare.extra;
        for (b, a) in cold.inline_boxes.iter_mut().zip(&cold.inline_anchors) {
            let at = if a.trailing {
                len
            } else {
                let mut p = (a.at as usize).min(len);
                while p > 0 && !self.content.is_char_boundary(p) {
                    p -= 1;
                }
                p
            };
            b.at = at as u32;
        }
    }

    /// The string as authored, before [`El::text_case`](crate::El::text_case).
    #[doc(hidden)] pub fn source_text(&self) -> &str {
        self.source_text_for(None)
    }

    /// Like [`Self::source_text`], resolving plain input content against `input`.
    #[doc(hidden)] pub fn source_text_for<'a>(&'a self, input: Option<&'a crate::el::InputSpec>) -> &'a str {
        self.cold.source.as_ref().map_or_else(|| self.display_str(input), |s| &s.text)
    }

    /// The authored text of `content[start..end]`.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn source_slice(&self, start: u32, end: u32) -> Option<&str> {
        self.source_slice_for(self.content_str(), start, end)
    }

    fn source_slice_for<'a>(&'a self, content: &'a str, start: u32, end: u32) -> Option<&'a str> {
        match &self.cold.source {
            None => content.get(start as usize..end as usize),
            Some(s) => {
                let (a, b) = s.source_range(start, end)?;
                s.text.get(a as usize..b as usize)
            }
        }
    }

    /// Like [`Self::source_slice`], without expanding `start == 0` across leading concealed bytes
    /// or `end >= content.len()` across trailing concealed bytes (for link and highlight labels),
    /// resolving plain input content against `input`.
    #[doc(hidden)] pub fn inner_source_slice_with<'a>(&'a self, input: Option<&'a crate::el::InputSpec>, start: u32, end: u32) -> Option<&'a str> {
        match &self.cold.source {
            None => self.display_str(input).get(start as usize..end as usize),
            Some(s) => {
                let (a, b) = s.inner_source_range(start, end)?;
                s.text.get(a as usize..b as usize)
            }
        }
    }

    /// The authored text of `content[start..end]` as copying takes it, without its
    /// [`El::uncopied`](crate::El::uncopied) bytes.
    #[doc(hidden)] pub fn copy_slice(&self, start: u32, end: u32) -> Option<String> {
        self.copy_slice_capped(start, end, usize::MAX).map(|(s, _)| s)
    }

    /// Like [`Self::copy_slice`], stopping at `max_bytes` UTF-8 bytes on a character boundary
    /// without materializing the full slice first. Returns `(text, truncated)`.
    #[doc(hidden)] pub fn copy_slice_capped(&self, start: u32, end: u32, max_bytes: usize) -> Option<(String, bool)> {
        if self.redacted {
            return None;
        }
        // An empty range copies nothing, even inside a cased character whose authored form
        // `source_slice` would widen it to.
        if end <= start {
            return Some((String::new(), false));
        }
        if self.cold.copy_edit.is_some() {
            return self.copy_edit_plain_capped(start as usize, end as usize, max_bytes);
        }
        let (cow, truncated) = self.extract_slice_capped_for(self.content_str(), start, end, Extract::COPY, max_bytes)?;
        Some((cow.into_owned(), truncated))
    }

    /// The replaced inline images (`InlineImage::label`) that say a label in place of their
    /// bytes: `(start, end, label)` in `content`.
    #[doc(hidden)] pub fn labelled_images(&self) -> impl Iterator<Item = (u32, u32, &str)> {
        self.cold.pills.iter().filter_map(|p| {
            let label = p.bare.as_deref().filter(|b| b.replace.is_some())?.label.as_deref()?;
            Some((p.start, p.end, label))
        })
    }

    /// `content[start..end]` as `how` reads it: the authored or the shown string, with or
    /// without its [`El::uncopied`](crate::El::uncopied) bytes, a labelled inline image by its
    /// label or its bytes. Borrowed when nothing in the range is left out or replaced; `None`
    /// when a piece's ends aren't on character boundaries.
    #[doc(hidden)] pub fn extract_slice(&self, start: u32, end: u32, how: Extract) -> Option<std::borrow::Cow<'_, str>> {
        self.extract_slice_for(self.content_str(), start, end, how)
    }

    /// Like [`Self::extract_slice`], operating on an already-resolved `content` slice.
    #[doc(hidden)] pub fn extract_slice_for<'a>(&'a self, content: &'a str, start: u32, end: u32, how: Extract) -> Option<std::borrow::Cow<'a, str>> {
        self.extract_slice_capped_for(content, start, end, how, usize::MAX).map(|(s, _)| s)
    }

    fn extract_slice_capped_for<'a>(
        &'a self,
        content: &'a str,
        start: u32,
        end: u32,
        how: Extract,
        max_bytes: usize,
    ) -> Option<(std::borrow::Cow<'a, str>, bool)> {
        let use_source_cuts = how.authored
            && self.cold.source.is_some()
            && ((how.drop_uncopied && !self.cold.source_uncopied.is_empty())
                || (how.a11y_ranges && !self.cold.source_a11y_replacements.is_empty()));
        if use_source_cuts && let Some(src) = &self.cold.source {
            let (sa, sb) = src.source_range(start, end)?;
            let mut cuts: SmallVec<Cut<'a>, 8> = SmallVec::new();
            if how.a11y_ranges {
                if !self.cold.source_a11y_replacements.is_empty() {
                    cuts.extend(
                        self.cold
                            .source_a11y_replacements
                            .iter()
                            .filter(|&&(a, b, _)| b > sa && a < sb)
                            .map(|(a, b, l)| (*a, *b, (*a >= sa && !l.is_empty()).then_some(l.as_str()))),
                    );
                } else {
                    cuts.extend(
                        self.cold
                            .a11y_replacements
                            .iter()
                            .filter_map(|(a, b, l)| {
                                let (ra, rb) = src.source_range(*a, *b)?;
                                (ra < rb && rb > sa && ra < sb)
                                    .then_some((ra, rb, (ra >= sa && !l.is_empty()).then_some(l.as_str())))
                            }),
                    );
                }
            }
            let rep_count = cuts.len();
            if how.labels {
                for (a, b, l) in self.labelled_images() {
                    if let Some((la, lb)) = src.source_range(a, b)
                        && la < lb
                        && lb > sa
                        && la < sb
                    {
                        let hit = cuts[..rep_count]
                            .iter()
                            .any(|&(ra, rb, _)| ra < lb && la < rb);
                        if !hit {
                            cuts.push((la, lb, Some(l)));
                        }
                    }
                }
            }
            if how.drop_uncopied {
                if !self.cold.source_uncopied.is_empty() {
                    for &(a, b) in &self.cold.source_uncopied {
                        if b > sa && a < sb {
                            push_uncopied_outside_reps(a, b, rep_count, &mut cuts);
                        }
                    }
                } else {
                    for &(a, b) in &self.cold.uncopied {
                        if let Some((ua, ub)) = src.source_range(a, b) && ua < ub && ub > sa && ua < sb {
                            push_uncopied_outside_reps(ua, ub, rep_count, &mut cuts);
                        }
                    }
                }
            }
            if cuts.is_empty() {
                return src.text.get(sa as usize..sb as usize).map(|s| {
                    let (head, truncated) = slice_utf8_capped(s, max_bytes);
                    (std::borrow::Cow::Borrowed(head), truncated)
                });
            }
            rune_core::sort::sort_by_u64_key_stable(&mut cuts, |c| u64::from(c.0));
            let mut out = String::with_capacity((sb.saturating_sub(sa) as usize).min(max_bytes));
            let mut at = sa;
            for (a, b, label) in cuts {
                if b <= at { continue; }
                if a > at && push_str_capped(&mut out, src.text.get(at as usize..a.min(sb) as usize)?, max_bytes) {
                    return Some((std::borrow::Cow::Owned(out), true));
                }
                if let Some(label) = label && push_str_capped(&mut out, label, max_bytes) {
                    return Some((std::borrow::Cow::Owned(out), true));
                }
                at = b;
            }
            let truncated = at < sb && push_str_capped(&mut out, src.text.get(at as usize..sb as usize)?, max_bytes);
            return Some((std::borrow::Cow::Owned(out), truncated));
        }
        let slice = |a: u32, b: u32| if how.authored {
            self.source_slice_for(content, a, b)
        } else {
            content.get(a as usize..b as usize)
        };
        let mut cuts: SmallVec<Cut<'a>, 8> = SmallVec::new();
        if how.a11y_ranges && !self.cold.a11y_replacements.is_empty() {
            cuts.extend(
                self.cold
                    .a11y_replacements
                    .iter()
                    .filter(|&&(a, b, _)| b > start && a < end)
                    .map(|(a, b, l)| (*a, *b, (*a >= start && !l.is_empty()).then_some(l.as_str()))),
            );
        }
        let rep_count = cuts.len();
        if how.labels {
            for (a, b, l) in self.labelled_images() {
                if b > start && a < end {
                    let hit = cuts[..rep_count]
                        .iter()
                        .any(|&(ra, rb, _)| ra < b && a < rb);
                    if !hit {
                        cuts.push((a, b, Some(l)));
                    }
                }
            }
        }
        if how.drop_uncopied {
            for &(a, b) in &self.cold.uncopied {
                if b > start && a < end {
                    push_uncopied_outside_reps(a, b, rep_count, &mut cuts);
                }
            }
        }
        if cuts.is_empty() {
            return slice(start, end).map(|s| {
                let (head, truncated) = slice_utf8_capped(s, max_bytes);
                (std::borrow::Cow::Borrowed(head), truncated)
            });
        }
        rune_core::sort::sort_by_u64_key_stable(&mut cuts, |c| u64::from(c.0));
        let mut out = String::with_capacity((end.saturating_sub(start) as usize).min(max_bytes));
        let mut at = start;
        for (a, b, label) in cuts {
            // Wholly inside what an earlier cut took.
            if b <= at { continue; }
            if a > at && push_str_capped(&mut out, slice(at, a.min(end))?, max_bytes) {
                return Some((std::borrow::Cow::Owned(out), true));
            }
            if let Some(label) = label && push_str_capped(&mut out, label, max_bytes) {
                return Some((std::borrow::Cow::Owned(out), true));
            }
            at = b;
        }
        let truncated = at < end && push_str_capped(&mut out, slice(at, end)?, max_bytes);
        Some((std::borrow::Cow::Owned(out), truncated))
    }

    /// Where inline link `link` goes, checked by [`crate::open_url::check_href`]: its
    /// [`Link::href`](crate::Link::href) when set, else its id as `ids` allows. `None` for a
    /// redacted text or an address that isn't safe to emit as an `<a href>`.
    #[doc(hidden)] pub fn resolved_link_href(&self, link: &Link, ids: LinkIds) -> Option<String> {
        if self.redacted {
            return None;
        }
        match (link.href.as_deref(), ids) {
            (Some(href), _) => crate::open_url::check_href(href).ok(),
            (None, LinkIds::Relative) => crate::open_url::check_href(&link.id).ok(),
            (None, LinkIds::Absolute) => crate::open_url::check(&link.id).ok(),
        }
    }
}

impl TextCold {
    /// Clears every byte-, line-, or paragraph-indexed vector tied to [`TextSpec::content`]
    /// (`wipe_links` when `wipe_sensitive`, else `links.clear()`).
    #[doc(hidden)] pub fn clear_content_ranges(&mut self, wipe_sensitive: bool) {
        self.isolates = None;
        let Some(r) = self.rare.get_mut_if_some() else { return };
        if wipe_sensitive {
            crate::el::wipe_links(&mut r.links);
        } else {
            r.links.clear();
        }
        r.uncopied.clear();
        r.no_wrap_ranges.clear();
        r.span_styles.clear();
        r.highlights.clear();
        let Some(e) = r.extra.get_mut_if_some() else { return };
        if wipe_sensitive {
            wipe_text_helps(&mut e.helps);
        } else {
            e.helps.clear();
        }
        e.span_hovers.clear();
        e.rings.clear();
        e.strikes.clear();
        e.double_strikes.clear();
        e.double_underlines.clear();
        e.overlines.clear();
        e.text_decorations.clear();
        e.span_boxes.clear();
        e.case_ranges.clear();
        e.text_stroke_ranges.clear();
        e.text_shadow_ranges.clear();
        e.concealed.clear();
        if wipe_sensitive {
            wipe_replacements(&mut e.replacements);
            wipe_replacements(&mut e.a11y_replacements);
            wipe_replacements(&mut e.source_a11y_replacements);
        } else {
            e.replacements.clear();
            e.a11y_replacements.clear();
            e.source_a11y_replacements.clear();
        }
        e.source_uncopied.clear();
        e.line_fills.clear();
        e.inline_boxes.clear();
        e.inline_anchors.clear();
        e.line_widgets.clear();
        e.pills.clear();
        e.blocks.clear();
        e.soft_breaks.clear();
        if let Some(mut copy_edit) = e.copy_edit.take() && wipe_sensitive {
            super::wipe_rich_copy_spec(&mut copy_edit);
        }
    }
}

impl TextSpec {
    /// Remaps `spans` and every byte-indexed [`TextCold`] run in place across a content transform
    /// (`apply_case`, `apply_isolates`). `inline_anchors` stay in authored coordinates for live
    /// text updates.
    #[doc(hidden)] pub fn remap_byte_ranges(
        &mut self,
        mut map_range: impl FnMut(u32, u32) -> (u32, u32),
        mut map_point: impl FnMut(u32) -> u32,
    ) {
        self.spans.remap_byte_ranges(&mut map_range);
        let Some(cold) = self.cold.get_mut_if_some() else { return };
        if let Some(isolates) = cold.isolates.as_deref_mut() {
            for r in isolates {
                (r.0, r.1) = map_range(r.0, r.1);
            }
        }
        if let Some(rare) = cold.rare.get_mut_if_some() {
            for link in &mut rare.links {
                (link.start, link.end) = map_range(link.start, link.end);
            }
            for r in &mut rare.uncopied {
                *r = map_range(r.0, r.1);
            }
            for r in &mut rare.no_wrap_ranges {
                *r = map_range(r.0, r.1);
            }
            for s in &mut rare.span_styles {
                let (a, b) = map_range(s.start(), s.end());
                *s = s.with_range(a, b);
            }
            for h in &mut rare.highlights {
                if h.is_caret() {
                    let at = map_point(h.start);
                    (h.start, h.end) = (at, at);
                } else {
                    (h.start, h.end) = map_range(h.start, h.end);
                }
            }
            let Some(extra) = rare.extra.get_mut_if_some() else { return };
            for help in &mut extra.helps {
                (help.start, help.end) = map_range(help.start, help.end);
            }
            for r in &mut extra.span_hovers {
                (r.0, r.1) = map_range(r.0, r.1);
            }
            for r in &mut extra.rings {
                (r.0, r.1) = map_range(r.0, r.1);
            }
            for r in &mut extra.strikes {
                (r.0, r.1) = map_range(r.0, r.1);
            }
            for r in &mut extra.double_strikes {
                (r.0, r.1) = map_range(r.0, r.1);
            }
            for r in &mut extra.double_underlines {
                (r.0, r.1) = map_range(r.0, r.1);
            }
            for r in &mut extra.overlines {
                (r.0, r.1) = map_range(r.0, r.1);
            }
            for d in &mut extra.text_decorations {
                (d.start, d.end) = map_range(d.start, d.end);
            }
            for b in &mut extra.span_boxes {
                (b.start, b.end) = map_range(b.start, b.end);
            }
            for r in &mut extra.case_ranges {
                (r.0, r.1) = map_range(r.0, r.1);
            }
            for r in &mut extra.text_stroke_ranges { (r.0, r.1) = map_range(r.0, r.1); }
            for r in &mut extra.text_shadow_ranges { (r.0, r.1) = map_range(r.0, r.1); }
            for r in &mut extra.concealed {
                *r = map_range(r.0, r.1);
            }
            for r in &mut extra.replacements {
                (r.0, r.1) = map_range(r.0, r.1);
            }
            for r in &mut extra.a11y_replacements {
                (r.0, r.1) = map_range(r.0, r.1);
            }
            for b in &mut extra.inline_boxes {
                b.at = map_point(b.at);
            }
            for w in &mut extra.line_widgets {
                w.at = map_point(w.at);
            }
            for f in &mut extra.line_fills {
                (f.start, f.end) = map_range(f.start, f.end);
            }
            // Flatten moves pills onto their marked content before case changes byte lengths.
            for p in &mut extra.pills {
                (p.start, p.end) = map_range(p.start, p.end);
            }
        }
    }

    /// Masks `self.content` in place and zeroizes the plain string (for layout of a hidden
    /// secure label or an exiting revealed one).
    #[doc(hidden)] pub fn conceal(&mut self) {
        if !self.redacted {
            return;
        }

        self.clear_shape();
        self.flags.set_sealed_isolates(false);
        let mask = if self.content.is_empty() {
            TextStr::EMPTY
        } else {
            TextStr::from_static(crate::edit::MULTILINE_SECURE_MASK)
        };
        self.content.wipe();
        self.content = mask;
        if let Some(mut src) = self.take_source() {
            wipe_string(&mut src.text);
        }
        self.set_case(None);
        self.spans.clear();
        if let Some(cold) = self.cold.get_mut_if_some() {
            cold.secure_revealed = false;
            cold.clear_content_ranges(true);
            cold.text_indent = 0.0;
            cold.mono_tab_columns = crate::text::DEFAULT_MONO_TAB_COLUMNS;
            if let Some(extra) = cold.rare.get_mut_if_some().and_then(|r| r.extra.get_mut_if_some()) {
                extra.hanging_indent = crate::text::HangingIndent::None;
                extra.line_layouts.clear();
                extra.line_height_mode = crate::text::LineHeightMode::Relative;
                extra.word_break = crate::text::WordBreak::Normal;
                extra.wrap_trailing_spaces = false;
                extra.text_wrap = None;
                extra.text_box_trim = crate::text::TextBoxTrim::None;
                extra.text_box_edge = crate::text::TextBoxEdge::TEXT;
                extra.word_spacing = 0.0;
                extra.font_width = crate::text::FontWidth::NORMAL;
                extra.font_synthesis = crate::text::FontSynthesis::ALL;
            }
        }
        self.cold.secure_concealed = true;
        self.wrap = false;
        self.set_wrap_anywhere(false);
        self.max_lines = 0;
    }

    /// Replaces `content` (the authored string) with its display-projected form (`El::text_case`,
    /// `El::text_case_range`, and static-text `El::conceal` / `El::replace_range`) and moves span,
    /// link, highlight, and other byte-indexed ranges onto it.
    #[doc(hidden)] pub fn apply_case(&mut self) {
        self.clear_shape();
        if self.redacted {
            self.set_case(None);
            if let Some(mut src) = self.take_source() { wipe_string(&mut src.text); }
            if let Some(extra) = self.cold.get_mut_if_some()
                .and_then(|c| c.rare.get_mut_if_some())
                .and_then(|r| r.extra.get_mut_if_some())
            {
                extra.case_ranges.clear();
                extra.concealed.clear();
                wipe_replacements(&mut extra.replacements);
                wipe_replacements(&mut extra.a11y_replacements);
                wipe_replacements(&mut extra.source_a11y_replacements);
                extra.source_uncopied.clear();
            }
            if self.collapses_hard_breaks()
                && self.cold.get().is_some_and(|c| c.secure_revealed)
                && crate::text::CaseSource::contains_hard_line_break(self.content.as_str())
            {
                self.content.materialize_owned();
                let (mut shown, mut src) = crate::text::CaseSource::project_with(
                    std::mem::take(&mut self.content).into_string(), None, &[], &[], &[], true,
                );
                self.remap_byte_ranges(|s, e| (src.shown(s, false), src.shown(e, true)), |a| src.shown(a, false));
                self.content = TextStr::owned_from_str(&shown);
                wipe_string(&mut shown);
                wipe_string(&mut src.text);
            }
            return;
        }
        if self.cold.get().is_some_and(|c| c.source.is_some()) { return; }
        // Ring boundaries need distinct brushes even when the surrounding styles match.
        // Do this once before shaping, not once per glyph run at paint time.
        if !self.spans.is_empty() && !self.cold.rings.is_empty() { split_spans_at_rings(&mut self.spans, &self.cold.rings); }
        if !self.has_display_projection() { return; }
        let collapse_hb = self.collapses_hard_breaks()
            && crate::text::CaseSource::contains_hard_line_break(self.content.as_str());
        let (concealed, replacements, prev_uncopied, prev_a11y) = if let Some(cold) = self.cold.get_mut_if_some() {
            let may_conceal = collapse_hb
                || !cold.concealed.is_empty()
                || cold.replacements.iter().any(|(_, _, rep)| rep.is_empty());
            let prev_uncopied = if may_conceal && !cold.uncopied.is_empty() { cold.uncopied.clone() } else { Vec::new() };
            let prev_a11y = if may_conceal && !cold.a11y_replacements.is_empty() { cold.a11y_replacements.clone() } else { Vec::new() };
            (std::mem::take(&mut cold.concealed), std::mem::take(&mut cold.replacements), prev_uncopied, prev_a11y)
        } else {
            (Vec::new(), Vec::new(), Vec::new(), Vec::new())
        };
        let (shown, source) = crate::text::CaseSource::project_with(
            std::mem::take(&mut self.content).into_string(),
            self.case(),
            &self.cold.case_ranges,
            &concealed,
            &replacements,
            collapse_hb,
        );
        self.remap_byte_ranges(|s, e| (source.shown(s, false), source.shown(e, true)), |a| source.shown(a, false));
        if let Some(cold) = self.cold.get_mut_if_some() {
            if !cold.case_ranges.is_empty() { cold.case_ranges.retain(|&(s, e, _)| s < e); }
            if !cold.a11y_replacements.is_empty() { sort_dedup_a11y_replacements(&mut cold.a11y_replacements); }
            let keep_cuts = source.has_concealed() || collapse_hb;
            if keep_cuts && !prev_uncopied.is_empty() {
                cold.source_uncopied = prev_uncopied;
            } else if !cold.source_uncopied.is_empty() {
                cold.source_uncopied.clear();
            }
            if keep_cuts && !prev_a11y.is_empty() {
                cold.source_a11y_replacements = prev_a11y;
            } else if !cold.source_a11y_replacements.is_empty() {
                cold.source_a11y_replacements.clear();
            }
        }
        self.content = shown.into();
        self.cold.source = Some(Box::new(source));
    }
}

#[cfg(test)]
#[path = "ranges_scratch_tests.rs"]
mod ranges_scratch_tests;
