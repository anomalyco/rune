//! The icon before an external link: a globe, GitHub's mark for github.com, or the site's own
//! favicon once an app has it (`markdown.css`'s `.markdown-link-favicon`).

use rune::{Icon, InlineIcon, Pixels};

use super::*;

/// `markdown-globe.svg`: a globe stroked in the link's colour.
pub static GLOBE: Icon = Icon {
    name: "md-link-globe",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="6" stroke="currentColor"/><ellipse cx="8" cy="8" rx="2.5" ry="6" stroke="currentColor"/><path d="M2 8h12" stroke="currentColor"/>"#,
};

/// `markdown-github.svg`: GitHub's mark, filled in the link's colour.
pub static GITHUB: Icon = Icon {
    name: "md-link-github",
    view: 16.0,
    body: r#"<path d="M8 0C3.58 0 0 3.58 0 8c0 3.54 2.29 6.53 5.47 7.59.4.07.55-.17.55-.38 0-.19-.01-.82-.01-1.49-2.23.49-2.69-.94-2.69-.94-.36-.92-.89-1.17-.89-1.17-.73-.5.06-.49.06-.49.8.06 1.22.82 1.22.82.71 1.21 1.87.86 2.33.66.07-.51.28-.86.51-1.06-1.78-.2-3.64-.89-3.64-3.95 0-.87.31-1.59.82-2.15-.08-.2-.36-1.02.08-2.12 0 0 .67-.21 2.2.82.64-.18 1.32-.27 2-.27s1.36.09 2 .27c1.53-1.04 2.2-.82 2.2-.82.44 1.1.16 1.92.08 2.12.51.56.82 1.27.82 2.15 0 3.07-1.87 3.75-3.65 3.95.29.25.54.73.54 1.48 0 1.07-.01 1.93-.01 2.19 0 .21.15.46.55.38A8.013 8.013 0 0 0 16 8c0-4.42-3.58-8-8-8z" fill="currentColor"/>"#,
};

/// What an app draws before an external link: the site's favicon, once it has it.
pub(super) type FaviconWire = (Rc<dyn Fn(&str) -> Option<Pixels>>, std::any::TypeId);

/// What an app draws before a link of any scheme, with its own glyph/image, colour, size and gap.
pub(super) type LinkMarkWire = (Rc<dyn Fn(&str) -> Option<InlineIcon>>, std::any::TypeId);

/// Sorted `(start, end)` byte ranges of every [`Style::Code`] span in an [`Inline`].
///
/// Built once per [`Inline`] when links are present (allocating nothing when there are no code
/// spans), giving `O(log K)` containment checks (and `O(1)` when empty) instead of scanning all
/// spans for every link.
pub(super) struct CodeSpans(Vec<(usize, usize)>);

impl CodeSpans {
    pub(super) const fn empty() -> Self {
        Self(Vec::new())
    }

    pub(super) fn from_inline(inl: &Inline) -> Self {
        if inl.links.is_empty() {
            return Self(Vec::new());
        }
        let mut ranges: Vec<(usize, usize)> = inl
            .spans
            .iter()
            .filter_map(|&(a, b, st)| (st == Style::Code).then_some((a as usize, b as usize)))
            .collect();
        if !ranges.is_sorted_by_key(|&(a, b)| (a, b)) {
            rune_core::sort::small_sort_unstable_by(&mut ranges, |a, b| a < b);
        }
        Self(ranges)
    }

    /// Whether byte range `a..b` lies within an inline code span (such as an autolinked
    /// inline-code URL or a [`Markdown::code_link`], as opposed to an enclosing outer link like
    /// `` [`code`](url) ``).
    #[inline]
    pub(super) fn contains(&self, a: usize, b: usize) -> bool {
        if self.0.is_empty() {
            return false;
        }
        let idx = self.0.partition_point(|&(ca, _)| ca <= a);
        idx > 0 && b <= self.0[idx - 1].1
    }
}

/// The host of an `http` or `https` URL, borrowed without its user, port or path.
pub(super) fn link_host(url: &str) -> Option<&str> {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")).or_else(|| {
        let (scheme, rest) = url.split_once("://")?;
        (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")).then_some(rest)
    })?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if host.starts_with('[') { host.split_inclusive(']').next().unwrap_or(host) } else { host.split(':').next().unwrap_or(host) };
    (!host.is_empty()).then_some(host)
}

impl MarkdownStyle {
    /// An icon `size` points square, `gap` points before the text, ahead of every link to an
    /// `http` or `https` page: a globe in the link's colour, GitHub's mark for github.com, or the
    /// site's favicon from [`Markdown::link_favicon`]. OpenCode's markdown sets them 14 and 4.
    /// None by default.
    pub fn link_icons(mut self, size: f32, gap: f32) -> Self {
        self.link_icon = Some([size.max(0.0), gap.max(0.0)]);
        self.invalidate_digest();
        self
    }
}

impl Markdown {
    /// The image to draw before a link to `url` in place of [`MarkdownStyle::link_icons`]'
    /// globe: the site's favicon, once the app has fetched and decoded it (`None` until then,
    /// and for sites it won't ask). GitHub links keep GitHub's mark.
    pub fn link_favicon(mut self, f: impl Fn(&str) -> Option<Pixels> + 'static) -> Self {
        let tid = links::type_id_of(&f);
        self.link_favicon = Some((Rc::new(f), tid));
        self
    }
    /// Cache key for [`Self::link_favicon`]: pass everything the favicon callback depends on
    /// beyond the URL (such as a loaded-favicon revision counter) so settled blocks and chunks
    /// with links stay memoised without re-querying every URL per frame, rebuilding only when
    /// the key changes.
    pub fn link_favicon_key(mut self, key: impl Hash) -> Self {
        self.link_keys.link_favicon = Some(crate::syntax::hash_of(key));
        self
    }
    /// An icon to draw before a link to `url`, of any scheme (such as an app's own `agent:id`
    /// links). `None` leaves the link as it is, falling back to [`MarkdownStyle::link_icons`] and
    /// [`Self::link_favicon`] on `http`/`https` links when enabled. `Some(icon)` draws `icon` with
    /// or without [`MarkdownStyle::link_icons`], and in place of that icon on a web link (including
    /// `github.com`). Links inside inline code (including [`Self::code_link`]) are also queried,
    /// while [`MarkdownStyle::link_icons`] and [`Self::link_favicon`] still skip them. Links drawn
    /// as [`Self::link_pill`] and links with no visible text receive none.
    ///
    /// Pair with [`Self::link_mark_key`] when the closure captures changing state so settled
    /// blocks, chunks and table widths stay memoised without re-querying every URL per frame.
    pub fn link_mark(mut self, f: impl Fn(&str) -> Option<InlineIcon> + 'static) -> Self {
        let tid = links::type_id_of(&f);
        self.link_mark = Some((Rc::new(f), tid));
        self
    }
    /// Cache key for [`Self::link_mark`]: pass everything the mark callback depends on beyond the
    /// URL (such as a state revision counter) so settled blocks, chunks and table widths with
    /// links stay memoised without re-querying every URL per frame, rebuilding only when the key
    /// changes.
    pub fn link_mark_key(mut self, key: impl Hash) -> Self {
        self.link_keys.link_mark = Some(crate::syntax::hash_of(key));
        self
    }
}

impl Renderer<'_> {
    /// `e`, the text of `inl`, with an icon before each link matched by [`Markdown::link_mark`] or
    /// (for `http`/`https` links when enabled) [`MarkdownStyle::link_icons`].
    pub(super) fn link_icons(
        &self,
        mut e: El,
        inl: &Inline,
        link_pills: &[(usize, usize, rune::PillStyle, Option<rune::Pixels>)],
    ) -> El {
        if (self.s.link_icon.is_none() && self.link_mark.is_none()) || inl.links.is_empty() {
            return e;
        }
        let code_spans = if self.s.link_icon.is_some() {
            CodeSpans::from_inline(inl)
        } else {
            CodeSpans::empty()
        };
        for (a, b, url) in &inl.links {
            if links::is_link_pill(link_pills, *a, *b) {
                continue;
            }
            if inl.text.get(*a..*b).is_none_or(|t| t.trim().is_empty()) {
                continue;
            }
            let icon = if let Some(mark) = self.link_mark.as_ref().and_then(|(f, _)| f(url)) {
                mark
            } else {
                let Some([size, gap]) = self.s.link_icon else { continue };
                if code_spans.contains(*a, *b) {
                    continue;
                }
                let Some(host) = link_host(url) else { continue };
                let is_github = host.eq_ignore_ascii_case("github.com");
                let icon = match self.link_favicon.as_ref().filter(|_| !is_github).and_then(|(f, _)| f(url)) {
                    Some(pixels) => InlineIcon::image(pixels).radius(2.0),
                    None => InlineIcon::glyph(if is_github { &GITHUB } else { &GLOBE }).color(self.s.accent),
                };
                icon.size(size).gap(gap)
            };
            e = e.inline_icon(*a, icon);
        }
        e
    }

    /// Adjusts table cell `(min, max)` content widths for inline icons placed ahead of links by
    /// [`Self::link_icons`].
    pub(super) fn link_icon_content_widths(
        &self,
        resolved: &Inline,
        spans: &[Span],
        link_pills: &[(usize, usize, rune::PillStyle, Option<rune::Pixels>)],
        font: TextStyle,
        (min, max): (f32, f32),
    ) -> (f32, f32) {
        if (self.s.link_icon.is_none() && self.link_mark.is_none()) || resolved.links.is_empty() {
            return (min, max);
        }
        let default_extra = self.s.link_icon.map(|[size, gap]| size + gap);
        if self.link_mark.is_none() && !default_extra.is_some_and(|x| x > 0.0 && x.is_finite()) {
            return (min, max);
        }
        let code_spans = if default_extra.is_some() {
            CodeSpans::from_inline(resolved)
        } else {
            CodeSpans::empty()
        };
        let mut max = max;
        let mut widest = 0.0f32;
        for (a, b, url) in &resolved.links {
            if links::is_link_pill(link_pills, *a, *b) {
                continue;
            }
            let Some(label) = resolved.text.get(*a..*b) else { continue };
            if label.trim().is_empty() {
                continue;
            }
            let extra = if let Some(mark) = self.link_mark.as_ref().and_then(|(f, _)| f(url)) {
                mark.extra_width()
            } else {
                let Some(extra) = default_extra else { continue };
                if code_spans.contains(*a, *b) || link_host(url).is_none() {
                    continue;
                }
                extra
            };
            if !(extra > 0.0 && extra.is_finite()) {
                continue;
            }
            // Text shaping rounds `(size + gap) * scale` (`rune-text::layout::shape_styles`),
            // adding up to 0.5 device px (0.5 pt at 1x) when non-zero.
            let extra = extra + 0.5;
            max += extra;
            // The icon stays attached to the link's opening word so it is never orphaned alone;
            // widen `min` to fit the icon and gap alongside that first token's minimum width.
            let first_end = label
                .char_indices()
                .find(|(_, c)| c.is_whitespace())
                .map_or(label.len(), |(idx, _)| idx);
            let first = &label[..first_end];
            let first_w = if first.is_empty() {
                0.0
            } else {
                let (rs, re) = (*a as u32, (*a + first_end) as u32);
                let sub: Vec<Span> = spans
                    .iter()
                    .filter(|sp| sp.start < re && rs < sp.end)
                    .map(|sp| Span {
                        start: sp.start.max(rs) - rs,
                        end: sp.end.min(re) - rs,
                        ..sp.clone()
                    })
                    .collect();
                let w = rune::text::content_widths(first, &sub, font).0;
                if w.is_finite() { w.max(0.0) } else { 0.0 }
            };
            widest = widest.max(first_w + extra);
        }
        let max = max.max(widest);
        (min.min(max).max(widest), max)
    }
}

#[cfg(test)]
#[path = "link_icon_tests.rs"]
mod tests;
