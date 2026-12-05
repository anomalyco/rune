//! String wiping, byte-range extraction, concealment, and text-case remapping on [`TextSpec`].

use crate::text::{Link, Span};

use super::{TextCold, TextSpec};

/// What [`TextSpec::extract_slice`] reads from a text's bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Extract {
    /// The authored string, before [`El::text_case`](crate::El::text_case), not the shown one.
    pub authored: bool,
    /// Leaves out [`El::uncopied`](crate::El::uncopied) bytes.
    pub drop_uncopied: bool,
    /// Says a replaced inline image by its `InlineImage::label`, if it has one.
    pub labels: bool,
}

impl Extract {
    /// Copying: the authored text without its uncopied bytes.
    pub(crate) const COPY: Extract = Extract { authored: true, drop_uncopied: true, labels: false };
    /// A screen reader: the authored text without its uncopied bytes, images by their labels.
    pub(crate) const SPOKEN: Extract = Extract { authored: true, drop_uncopied: true, labels: true };
    /// An exported page: the authored text (CSS `text-transform` supplies visual casing) without
    /// its uncopied bytes, images by their labels.
    pub(crate) const EXPORT: Extract = Self::SPOKEN;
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

impl Drop for TextSpec {
    fn drop(&mut self) {
        if self.redacted {
            wipe_string(&mut self.content);
            if let Some(src) = &mut self.source {
                wipe_string(&mut src.text);
            }
        }
    }
}

impl TextSpec {
    /// Zeroizes the shown string (spare capacity included) and shows `content` instead.
    pub(crate) fn replace_content(&mut self, content: String) {
        wipe_string(&mut self.content);
        self.content = content;
        self.shape = None;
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
        let cold = &mut *self.cold;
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
        self.source.as_ref().map_or_else(|| self.content_str(), |s| &s.text)
    }

    /// The authored text of `content[start..end]`.
    pub(crate) fn source_slice(&self, start: u32, end: u32) -> Option<&str> {
        match &self.source {
            None => self.content_str().get(start as usize..end as usize),
            Some(s) => s.text.get(s.source(start, false) as usize..s.source(end, true) as usize),
        }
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
        let slice = |a: u32, b: u32| if how.authored {
            self.source_slice(a, b)
        } else {
            self.content_str().get(a as usize..b as usize)
        };
        let within = |&(a, b, _): &(u32, u32, Option<&str>)| b > start && a < end;
        let mut cuts: Vec<(u32, u32, Option<&str>)> = Vec::new();
        if how.labels {
            cuts.extend(self.labelled_images().map(|(a, b, l)| (a, b, Some(l))).filter(within));
        }
        if how.drop_uncopied {
            cuts.extend(self.cold.uncopied.iter().map(|&(a, b)| (a, b, None)).filter(within));
        }
        if cuts.is_empty() {
            return slice(start, end).map(std::borrow::Cow::Borrowed);
        }
        cuts.sort_by_key(|c| c.0);
        let mut out = String::new();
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
        if wipe_sensitive {
            crate::el::wipe_links(&mut self.links);
            wipe_text_helps(&mut self.helps);
        } else {
            self.links.clear();
            self.helps.clear();
        }
        self.uncopied.clear();
        self.rings.clear();
        self.strikes.clear();
        self.double_strikes.clear();
        self.double_underlines.clear();
        self.overlines.clear();
        self.span_boxes.clear();
        self.no_wrap_ranges.clear();
        self.span_styles.clear();
        self.highlights.clear();
        self.line_fills.clear();
        self.isolates.clear();
        self.inline_boxes.clear();
        self.inline_anchors.clear();
        self.line_widgets.clear();
        self.pills.clear();
        self.blocks.clear();
        self.soft_breaks.clear();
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
        for span in &mut self.spans {
            (span.start, span.end) = map_range(span.start, span.end);
        }
        if let Some(cold) = self.cold.get_mut_if_some() {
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
            for b in &mut cold.span_boxes {
                (b.start, b.end) = map_range(b.start, b.end);
            }
            for r in &mut cold.no_wrap_ranges {
                *r = map_range(r.0, r.1);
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
                (h.start, h.end) = map_range(h.start, h.end);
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

        self.shape = None;
        let mask = if self.content.is_empty() {
            String::new()
        } else {
            crate::edit::MULTILINE_SECURE_MASK.to_owned()
        };
        wipe_string(&mut self.content);
        self.content = mask;
        if let Some(mut src) = self.source.take() {
            wipe_string(&mut src.text);
        }
        self.case = None;
        self.spans.clear();
        if let Some(cold) = self.cold.get_mut_if_some() {
            cold.secure_revealed = false;
            cold.clear_content_ranges(true);
            cold.text_indent = 0.0;
            cold.hanging_indent = crate::text::HangingIndent::None;
            cold.mono_tab_columns = crate::text::DEFAULT_MONO_TAB_COLUMNS;
            cold.line_height_mode = crate::text::LineHeightMode::Relative;
        }
        self.wrap = false;
        self.wrap_anywhere = false;
        self.max_lines = 0;
    }

    /// Replaces `content` (the authored string) with its cased form and moves span and link
    /// ranges onto it.
    pub(crate) fn apply_case(&mut self) {
        self.shape = None;
        if self.redacted {
            self.case = None;
            return;
        }
        // Ring boundaries need distinct brushes even when the surrounding styles match.
        // Do this once before shaping, not once per glyph run at paint time.
        if !self.cold.rings.is_empty() {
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
            self.spans = spans;
        }
        let Some(case) = self.case else { return };
        let (shown, source) = crate::text::CaseSource::new(case, std::mem::take(&mut self.content));
        self.remap_byte_ranges(
            |start, end| (source.shown(start, false), source.shown(end, true)),
            |at| source.shown(at, false),
        );
        self.content = shown;
        self.source = Some(Box::new(source));
    }
}
