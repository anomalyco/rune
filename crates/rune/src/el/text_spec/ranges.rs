//! String wiping, byte-range extraction, concealment, and text-case remapping on [`TextSpec`].

use crate::text::{Link, Span};

use super::{SharedSpans, TextCold, TextSpec, TextStr};

/// What [`TextSpec::extract_slice`] reads from a text's bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Extract {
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
    pub(crate) const COPY: Extract = Extract { authored: true, drop_uncopied: true, labels: false, a11y_ranges: false };
    /// A screen reader: the authored text without its uncopied bytes, images by their labels,
    /// and per-range accessibility replacements/exclusions applied.
    pub(crate) const SPOKEN: Extract = Extract { authored: true, drop_uncopied: true, labels: true, a11y_ranges: true };
    /// An exported page: the authored text (CSS `text-transform` supplies visual casing) without
    /// its uncopied bytes, images by their labels.
    pub(crate) const EXPORT: Extract = Extract { authored: true, drop_uncopied: true, labels: true, a11y_ranges: false };
}

/// Where [`TextSpec::resolved_link_href`] takes an address from for a link with no
/// [`Link::href`](crate::Link::href).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LinkIds {
    /// Its id, relative paths too: an exported page, where the id is a link beside it.
    Relative,
    /// Its id only when it's a web or mail address (`open_url::check`): HTML that leaves the
    /// app, where an opaque id means nothing.
    Absolute,
}

/// Wipes `s` (its spare capacity included) and frees its allocation, matching `TextEdit`.
pub(crate) fn wipe_string(s: &mut String) {
    drop(crate::edit::Wiped(std::mem::take(s)));
}

/// Wipes every string owned by `links` and clears the list.
pub(crate) fn wipe_links(links: &mut Vec<Link>) {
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
pub(crate) fn sort_dedup_a11y_replacements(list: &mut Vec<(u32, u32, String)>) {
    list.sort_by_key(|&(s, e, _)| (s, e));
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

/// Emits the sub-ranges of `a..b` outside sorted disjoint `reps` into `cuts`.
fn push_uncopied_outside_reps<'a>(
    mut a: u32,
    b: u32,
    reps: &[(u32, u32, Option<&'a str>)],
    cuts: &mut Vec<(u32, u32, Option<&'a str>)>,
) {
    for &(ra, rb, _) in reps {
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
fn wipe_replacements(replacements: &mut Vec<(u32, u32, String)>) {
    for (_, _, rep) in replacements.iter_mut() {
        wipe_string(rep);
    }
    replacements.clear();
}

/// Wipes the copied model text and pre-evaluated pill strings owned by a `RichCopySpec`.
fn wipe_rich_copy_spec(spec: &mut super::RichCopySpec) {
    wipe_string(&mut spec.edit.text);
    for (_, _, rep) in &mut spec.pill_replacements {
        wipe_string(rep);
    }
    spec.pill_replacements.clear();
}

/// Strips sorted `uncopied` byte ranges (such as isolate marks inserted by `apply_isolates`)
/// strictly before display byte `d`, mapping `content` offsets back to `TextEdit` display bytes.
fn strip_uncopied_offset(d: usize, uncopied: &[(u32, u32)]) -> usize {
    let mut removed = 0usize;
    let mut prev_end = 0usize;
    for &(ua, ub) in uncopied {
        let (ua, ub) = ((ua as usize).max(prev_end), ub as usize);
        if ua >= d {
            break;
        }
        if ub > ua {
            let end = ub.min(d);
            removed += end - ua;
            prev_end = end;
        }
    }
    d.saturating_sub(removed)
}

/// Serializes model byte range `range` of `rich` to plain text, substituting each wholly
/// contained pre-evaluated pill payload and preserving display labels for partial or unmapped pills.
fn serialize_rich_copy_plain(
    rich: &super::RichCopySpec,
    range: std::ops::Range<usize>,
) -> String {
    let text = rich.edit.text.as_str();
    let len = text.len();
    let a = text.floor_char_boundary(range.start.min(len));
    let b = text.floor_char_boundary(range.end.min(len));
    if b <= a {
        return String::new();
    }
    if rich.pill_replacements.is_empty() {
        return text[a..b].to_owned();
    }
    let mut out = String::with_capacity(b - a);
    let mut at = a;
    for (pa, pb, rep) in &rich.pill_replacements {
        let (pa, pb) = (*pa, *pb);
        if pb <= a {
            continue;
        }
        if pa >= b {
            break;
        }
        if pa < at || pb > b {
            continue;
        }
        out.push_str(&text[at..pa]);
        out.push_str(rep);
        at = pb;
    }
    if at < b {
        out.push_str(&text[at..b]);
    }
    out
}

impl Drop for TextSpec {
    fn drop(&mut self) {
        if self.redacted {
            self.content.wipe();
            if let Some(rare) = self.cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some()) {
                if let Some(src) = &mut rare.source {
                    wipe_string(&mut src.text);
                }
                wipe_replacements(&mut rare.replacements);
                wipe_replacements(&mut rare.a11y_replacements);
                wipe_replacements(&mut rare.source_a11y_replacements);
                if let Some(mut copy_edit) = rare.copy_edit.take() {
                    wipe_rich_copy_spec(&mut copy_edit);
                }
            }
        }
    }
}

impl TextSpec {
    /// Zeroizes the shown string (spare capacity included) and shows `content` instead.
    pub(crate) fn replace_content(&mut self, mut content: TextStr) {
        self.content.wipe();
        if self.redacted {
            content.materialize_owned();
        }
        self.content = content;
        self.set_input_plain_content(false);
        if let Some(cold) = self.cold.get_mut_if_some() {
            cold.secure_concealed = false;
        }
        self.clear_shape();
    }

    /// Re-resolves each `El::inline` box offset from its authored anchor against the new live
    /// `content`: a box placed at the end of a non-empty placeholder (`trailing`) stays at
    /// `content.len()`; any other offset stays at its authored byte clamped down to the nearest
    /// UTF-8 char boundary in `content`.
    pub(crate) fn remap_inline_boxes_for_live(&mut self) {
        if self.cold.inline_boxes.is_empty() {
            return;
        }
        let len = self.content.len();
        let cold = &mut *self.cold.rare;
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
    pub(crate) fn source_text(&self) -> &str {
        self.source_text_for(None)
    }

    /// Like [`Self::source_text`], resolving plain input content against `input`.
    pub(crate) fn source_text_for<'a>(&'a self, input: Option<&'a crate::el::InputSpec>) -> &'a str {
        self.cold.source.as_ref().map_or_else(|| self.display_str(input), |s| &s.text)
    }

    /// The authored text of `content[start..end]`.
    #[cfg(test)]
    pub(crate) fn source_slice(&self, start: u32, end: u32) -> Option<&str> {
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
    pub(crate) fn inner_source_slice_with<'a>(&'a self, input: Option<&'a crate::el::InputSpec>, start: u32, end: u32) -> Option<&'a str> {
        match &self.cold.source {
            None => self.display_str(input).get(start as usize..end as usize),
            Some(s) => {
                let (a, b) = s.inner_source_range(start, end)?;
                s.text.get(a as usize..b as usize)
            }
        }
    }

    /// Maps display byte range `start..end` in `self.content` onto model bytes of
    /// `self.cold.copy_edit`, stripping any `uncopied` isolate marks and reversing display
    /// transforms via `TextEdit::display_map_cow`.
    pub(crate) fn copy_edit_model_range(
        &self,
        start: usize,
        end: usize,
    ) -> Option<(&super::RichCopySpec, std::ops::Range<usize>)> {
        if self.redacted {
            return None;
        }
        let rich = self.cold.copy_edit.as_deref()?;
        let len = self.content_str().len();
        let (a, b) = (start.min(len), end.min(len));
        if b <= a {
            return Some((rich, 0..0));
        }
        let (da, db) = if let Some(src) = &self.cold.source {
            let (sa, sb) = src.source_range(a as u32, b as u32)?;
            let uncopied = if !self.cold.source_uncopied.is_empty() {
                &self.cold.source_uncopied
            } else {
                &self.cold.uncopied
            };
            (
                strip_uncopied_offset(sa as usize, uncopied),
                strip_uncopied_offset(sb as usize, uncopied),
            )
        } else if !self.cold.uncopied.is_empty() {
            (
                strip_uncopied_offset(a, &self.cold.uncopied),
                strip_uncopied_offset(b, &self.cold.uncopied),
            )
        } else {
            (a, b)
        };
        if db <= da {
            return Some((rich, 0..0));
        }
        let dm = rich.edit.display_map_cow();
        let ma = dm.display_to_model_start(da);
        let mb = dm.display_to_model(db);
        Some((rich, ma..mb.max(ma)))
    }

    /// The authored text of `content[start..end]` as copying takes it, without its
    /// [`El::uncopied`](crate::El::uncopied) bytes.
    pub(crate) fn copy_slice(&self, start: u32, end: u32) -> Option<String> {
        if self.redacted {
            return None;
        }
        // An empty range copies nothing, even inside a cased character whose authored form
        // `source_slice` would widen it to.
        if end <= start {
            return Some(String::new());
        }
        if let Some((rich, model_range)) = self.copy_edit_model_range(start as usize, end as usize) {
            return Some(serialize_rich_copy_plain(rich, model_range));
        }
        self.extract_slice(start, end, Extract::COPY).map(std::borrow::Cow::into_owned)
    }

    /// The replaced inline images (`InlineImage::label`) that say a label in place of their
    /// bytes: `(start, end, label)` in `content`.
    pub(crate) fn labelled_images(&self) -> impl Iterator<Item = (u32, u32, &str)> {
        self.cold.pills.iter().filter_map(|p| {
            let label = p.bare.as_deref().filter(|b| b.replace.is_some())?.label.as_deref()?;
            Some((p.start, p.end, label))
        })
    }

    /// `content[start..end]` as `how` reads it: the authored or the shown string, with or
    /// without its [`El::uncopied`](crate::El::uncopied) bytes, a labelled inline image by its
    /// label or its bytes. Borrowed when nothing in the range is left out or replaced; `None`
    /// when a piece's ends aren't on character boundaries.
    pub(crate) fn extract_slice(&self, start: u32, end: u32, how: Extract) -> Option<std::borrow::Cow<'_, str>> {
        self.extract_slice_for(self.content_str(), start, end, how)
    }

    /// Like [`Self::extract_slice`], operating on an already-resolved `content` slice.
    pub(crate) fn extract_slice_for<'a>(&'a self, content: &'a str, start: u32, end: u32, how: Extract) -> Option<std::borrow::Cow<'a, str>> {
        let use_source_cuts = how.authored
            && self.cold.source.is_some()
            && ((how.drop_uncopied && !self.cold.source_uncopied.is_empty())
                || (how.a11y_ranges && !self.cold.source_a11y_replacements.is_empty()));
        if use_source_cuts && let Some(src) = &self.cold.source {
            let (sa, sb) = src.source_range(start, end)?;
            let within = |&(a, b, _): &(u32, u32, Option<&str>)| b > sa && a < sb;
            let mut a11y_reps: Vec<(u32, u32, Option<&str>)> = Vec::new();
            if how.a11y_ranges {
                if !self.cold.source_a11y_replacements.is_empty() {
                    a11y_reps.extend(
                        self.cold
                            .source_a11y_replacements
                            .iter()
                            .filter(|&&(a, b, _)| b > sa && a < sb)
                            .map(|(a, b, l)| (*a, *b, (*a >= sa && !l.is_empty()).then_some(l.as_str()))),
                    );
                } else {
                    a11y_reps.extend(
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
            let mut cuts = if how.labels || how.drop_uncopied {
                let mut cuts = a11y_reps.clone();
                if how.labels {
                    cuts.extend(
                        self.labelled_images()
                            .filter_map(|(a, b, l)| {
                                let (la, lb) = src.source_range(a, b)?;
                                let hit = a11y_reps.iter().any(|&(ra, rb, _)| ra < lb && la < rb);
                                (la < lb && !hit).then_some((la, lb, Some(l)))
                            })
                            .filter(within),
                    );
                }
                if how.drop_uncopied {
                    if !self.cold.source_uncopied.is_empty() {
                        for &(a, b) in &self.cold.source_uncopied {
                            if b > sa && a < sb {
                                push_uncopied_outside_reps(a, b, &a11y_reps, &mut cuts);
                            }
                        }
                    } else {
                        for &(a, b) in &self.cold.uncopied {
                            if let Some((ua, ub)) = src.source_range(a, b) && ua < ub && ub > sa && ua < sb {
                                push_uncopied_outside_reps(ua, ub, &a11y_reps, &mut cuts);
                            }
                        }
                    }
                }
                cuts
            } else {
                a11y_reps
            };
            if cuts.is_empty() {
                return src.text.get(sa as usize..sb as usize).map(std::borrow::Cow::Borrowed);
            }
            cuts.sort_by_key(|c| c.0);
            let mut out = String::with_capacity(sb.saturating_sub(sa) as usize);
            let mut at = sa;
            for (a, b, label) in cuts {
                if b <= at { continue; }
                if a > at { out.push_str(src.text.get(at as usize..a.min(sb) as usize)?); }
                if let Some(label) = label { out.push_str(label); }
                at = b;
            }
            if at < sb { out.push_str(src.text.get(at as usize..sb as usize)?); }
            return Some(std::borrow::Cow::Owned(out));
        }
        let slice = |a: u32, b: u32| if how.authored {
            self.source_slice_for(content, a, b)
        } else {
            content.get(a as usize..b as usize)
        };
        let within = |&(a, b, _): &(u32, u32, Option<&str>)| b > start && a < end;
        let mut a11y_reps: Vec<(u32, u32, Option<&str>)> = Vec::new();
        if how.a11y_ranges && !self.cold.a11y_replacements.is_empty() {
            a11y_reps.extend(
                self.cold
                    .a11y_replacements
                    .iter()
                    .filter(|&&(a, b, _)| b > start && a < end)
                    .map(|(a, b, l)| (*a, *b, (*a >= start && !l.is_empty()).then_some(l.as_str()))),
            );
        }
        let mut cuts = if how.labels || how.drop_uncopied {
            let mut cuts = a11y_reps.clone();
            if how.labels {
                cuts.extend(
                    self.labelled_images()
                        .filter(|&(a, b, _)| !a11y_reps.iter().any(|&(ra, rb, _)| ra < b && a < rb))
                        .map(|(a, b, l)| (a, b, Some(l)))
                        .filter(within),
                );
            }
            if how.drop_uncopied {
                for &(a, b) in &self.cold.uncopied {
                    if b > start && a < end {
                        push_uncopied_outside_reps(a, b, &a11y_reps, &mut cuts);
                    }
                }
            }
            cuts
        } else {
            a11y_reps
        };
        if cuts.is_empty() {
            return slice(start, end).map(std::borrow::Cow::Borrowed);
        }
        cuts.sort_by_key(|c| c.0);
        let mut out = String::with_capacity(end.saturating_sub(start) as usize);
        let mut at = start;
        for (a, b, label) in cuts {
            // Wholly inside what an earlier cut took.
            if b <= at { continue; }
            if a > at { out.push_str(slice(at, a.min(end))?); }
            if let Some(label) = label { out.push_str(label); }
            at = b;
        }
        if at < end { out.push_str(slice(at, end)?); }
        Some(std::borrow::Cow::Owned(out))
    }

    /// Where inline link `link` goes, checked by [`crate::open_url::check_href`]: its
    /// [`Link::href`](crate::Link::href) when set, else its id as `ids` allows. `None` for a
    /// redacted text or an address that isn't safe to emit as an `<a href>`.
    pub(crate) fn resolved_link_href(&self, link: &Link, ids: LinkIds) -> Option<String> {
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
    pub(crate) fn clear_content_ranges(&mut self, wipe_sensitive: bool) {
        let Some(r) = self.rare.get_mut_if_some() else { return };
        if wipe_sensitive {
            crate::el::wipe_links(&mut r.links);
            wipe_text_helps(&mut r.helps);
        } else {
            r.links.clear();
            r.helps.clear();
        }
        r.uncopied.clear();
        r.rings.clear();
        r.strikes.clear();
        r.double_strikes.clear();
        r.double_underlines.clear();
        r.overlines.clear();
        r.text_decorations.clear();
        r.span_boxes.clear();
        r.no_wrap_ranges.clear();
        r.case_ranges.clear();
        r.concealed.clear();
        if wipe_sensitive {
            wipe_replacements(&mut r.replacements);
            wipe_replacements(&mut r.a11y_replacements);
            wipe_replacements(&mut r.source_a11y_replacements);
        } else {
            r.replacements.clear();
            r.a11y_replacements.clear();
            r.source_a11y_replacements.clear();
        }
        r.source_uncopied.clear();
        r.span_styles.clear();
        r.highlights.clear();
        r.line_fills.clear();
        r.isolates.clear();
        r.inline_boxes.clear();
        r.inline_anchors.clear();
        r.line_widgets.clear();
        r.pills.clear();
        r.blocks.clear();
        r.soft_breaks.clear();
        if let Some(mut copy_edit) = r.copy_edit.take() && wipe_sensitive {
            wipe_rich_copy_spec(&mut copy_edit);
        }
    }
}

impl TextSpec {
    /// Remaps `spans` and every byte-indexed [`TextCold`] run in place across a content transform
    /// (`apply_case`, `apply_isolates`). `inline_anchors` stay in authored coordinates for live
    /// text updates.
    pub(crate) fn remap_byte_ranges(
        &mut self,
        mut map_range: impl FnMut(u32, u32) -> (u32, u32),
        mut map_point: impl FnMut(u32) -> u32,
    ) {
        self.spans.remap_byte_ranges(&mut map_range);
        if let Some(cold) = self.cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some()) {
            for link in &mut cold.links {
                (link.start, link.end) = map_range(link.start, link.end);
            }
            for help in &mut cold.helps {
                (help.start, help.end) = map_range(help.start, help.end);
            }
            for r in &mut cold.uncopied {
                *r = map_range(r.0, r.1);
            }
            for r in &mut cold.rings {
                (r.0, r.1) = map_range(r.0, r.1);
            }
            for r in &mut cold.strikes {
                (r.0, r.1) = map_range(r.0, r.1);
            }
            for r in &mut cold.double_strikes {
                (r.0, r.1) = map_range(r.0, r.1);
            }
            for r in &mut cold.double_underlines {
                (r.0, r.1) = map_range(r.0, r.1);
            }
            for r in &mut cold.overlines {
                (r.0, r.1) = map_range(r.0, r.1);
            }
            for d in &mut cold.text_decorations {
                (d.start, d.end) = map_range(d.start, d.end);
            }
            for b in &mut cold.span_boxes {
                (b.start, b.end) = map_range(b.start, b.end);
            }
            for r in &mut cold.no_wrap_ranges {
                *r = map_range(r.0, r.1);
            }
            for r in &mut cold.case_ranges {
                (r.0, r.1) = map_range(r.0, r.1);
            }
            for r in &mut cold.concealed {
                *r = map_range(r.0, r.1);
            }
            for r in &mut cold.replacements {
                (r.0, r.1) = map_range(r.0, r.1);
            }
            for r in &mut cold.a11y_replacements {
                (r.0, r.1) = map_range(r.0, r.1);
            }
            for s in &mut cold.span_styles {
                let (a, b) = map_range(s.start(), s.end());
                *s = s.with_range(a, b);
            }
            for b in &mut cold.inline_boxes {
                b.at = map_point(b.at);
            }
            for w in &mut cold.line_widgets {
                w.at = map_point(w.at);
            }
            for h in &mut cold.highlights {
                if h.is_caret() {
                    let at = map_point(h.start);
                    (h.start, h.end) = (at, at);
                } else {
                    (h.start, h.end) = map_range(h.start, h.end);
                }
            }
            for f in &mut cold.line_fills {
                (f.start, f.end) = map_range(f.start, f.end);
            }
            for r in &mut cold.isolates {
                (r.0, r.1) = map_range(r.0, r.1);
            }
            // Flatten moves pills onto their marked content before case changes byte lengths.
            for p in &mut cold.pills {
                (p.start, p.end) = map_range(p.start, p.end);
            }
        }
    }

    /// Masks `self.content` in place and zeroizes the plain string (for layout of a hidden
    /// secure label or an exiting revealed one).
    pub(crate) fn conceal(&mut self) {
        if !self.redacted {
            return;
        }

        self.clear_shape();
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
            if let Some(rare) = cold.rare.get_mut_if_some() {
                rare.hanging_indent = crate::text::HangingIndent::None;
                rare.line_layouts.clear();
                rare.line_height_mode = crate::text::LineHeightMode::Relative;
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
    pub(crate) fn apply_case(&mut self) {
        self.clear_shape();
        if self.redacted {
            self.set_case(None);
            if let Some(rare) = self.cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some()) {
                rare.case_ranges.clear();
                rare.concealed.clear();
                wipe_replacements(&mut rare.replacements);
                wipe_replacements(&mut rare.a11y_replacements);
                wipe_replacements(&mut rare.source_a11y_replacements);
                rare.source_uncopied.clear();
            }
            return;
        }
        // Ring boundaries need distinct brushes even when the surrounding styles match.
        // Do this once before shaping, not once per glyph run at paint time.
        if !self.cold.rings.is_empty() {
            if self.spans.is_color_shared() {
                let _ = self.spans.as_mut_slice();
            }
            let mut spans = Vec::new();
            for span in &self.spans {
                let mut bounds = vec![span.start, span.end];
                for &(a, b, _, _) in &self.cold.rings {
                    bounds.extend([a, b].into_iter().filter(|&p| span.start < p && p < span.end));
                }
                bounds.sort_unstable();
                bounds.dedup();
                spans.extend(bounds.windows(2).map(|w| Span { start: w[0], end: w[1], ..span.clone() }));
            }
            self.spans = SharedSpans::from_vec(spans);
        }
        if !self.has_display_projection() {
            return;
        }
        let (concealed, replacements, prev_uncopied, prev_a11y) = if let Some(cold) = self.cold.get_mut_if_some() {
            let may_conceal = !cold.concealed.is_empty()
                || cold.replacements.iter().any(|(_, _, rep)| rep.is_empty());
            let prev_uncopied = if may_conceal && !cold.uncopied.is_empty() {
                cold.uncopied.clone()
            } else {
                Vec::new()
            };
            let prev_a11y = if may_conceal && !cold.a11y_replacements.is_empty() {
                cold.a11y_replacements.clone()
            } else {
                Vec::new()
            };
            (
                std::mem::take(&mut cold.concealed),
                std::mem::take(&mut cold.replacements),
                prev_uncopied,
                prev_a11y,
            )
        } else {
            (Vec::new(), Vec::new(), Vec::new(), Vec::new())
        };
        let (shown, source) = crate::text::CaseSource::project(
            std::mem::take(&mut self.content).into_string(),
            self.case(),
            &self.cold.case_ranges,
            &concealed,
            &replacements,
        );
        self.remap_byte_ranges(
            |start, end| (source.shown(start, false), source.shown(end, true)),
            |at| source.shown(at, false),
        );
        if let Some(cold) = self.cold.get_mut_if_some() {
            if !cold.case_ranges.is_empty() {
                cold.case_ranges.retain(|&(s, e, _)| s < e);
            }
            if !cold.a11y_replacements.is_empty() {
                sort_dedup_a11y_replacements(&mut cold.a11y_replacements);
            }
            if source.has_concealed() && !prev_uncopied.is_empty() {
                cold.source_uncopied = prev_uncopied;
            } else {
                cold.source_uncopied.clear();
            }
            if source.has_concealed() && !prev_a11y.is_empty() {
                cold.source_a11y_replacements = prev_a11y;
            } else {
                cold.source_a11y_replacements.clear();
            }
        }
        self.content = shown.into();
        self.cold.source = Some(Box::new(source));
    }
}
