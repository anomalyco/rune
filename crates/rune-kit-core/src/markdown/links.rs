//! Links in Markdown: their handlers, looks and rings, and wiring them onto the text.
use super::*;
use rune::PointerPress;

pub(super) const HIGHLIGHT_LINK_PREFIX: &str = "\0rune-md-hl:";
pub(super) type ErasedLinkCall = Rc<dyn Fn(&mut dyn std::any::Any, &str, &mut Tx)>;

#[derive(Clone)]
pub(super) struct HighlightWire {
    pub(super) wire: Rc<dyn Fn(El, Option<ErasedLinkCall>) -> El>,
    pub(super) type_id: std::any::TypeId,
    pub(super) captures: bool,
}

pub(super) fn highlight_wire_memoable(wire: Option<&HighlightWire>, key: Option<u64>) -> bool {
    match wire {
        None => true,
        Some(w) => !w.captures || key.is_some(),
    }
}

#[derive(Clone)]
pub(super) struct LinkWire {
    pub(super) wire: Rc<dyn Fn(El) -> El>,
    pub(super) type_id: std::any::TypeId,
    pub(super) captures: bool,
}
pub(super) type LinkLook = Rc<dyn Fn(&str) -> Option<(Span, LinkPaint)>>;
pub(super) type LinkRing = Rc<dyn Fn(&str) -> Option<(Color, f32)>>;
pub(super) type LinkHelp = (Rc<dyn Fn(&str) -> Option<String>>, std::any::TypeId);
pub(super) type LinkTargets = Rc<dyn Fn(&str) -> bool>;
pub(super) type CodeLink = (Rc<dyn Fn(&str) -> Option<String>>, Color);
pub(super) type LinkPillWire = (Rc<dyn Fn(&str) -> Option<(rune::PillStyle, Option<rune::Pixels>)>>, std::any::TypeId);
pub(super) type ResolvedLinkPills = Vec<(usize, usize, rune::PillStyle, Option<rune::Pixels>)>;

/// Explicit caller-supplied cache keys for capturing link callbacks, so settled blocks and
/// 32-block chunks containing links stay memoised across streaming tokens and invalidate only
/// when the key changes.
#[derive(Clone, Copy, Default)]
pub(super) struct LinkMemoKeys {
    pub(super) on_link: Option<u64>,
    pub(super) on_link_secondary: Option<u64>,
    pub(super) on_link_hover: Option<u64>,
    pub(super) on_highlight: Option<u64>,
    pub(super) link_help: Option<u64>,
    pub(super) link_favicon: Option<u64>,
    pub(super) link_mark: Option<u64>,
    pub(super) link_pill: Option<u64>,
}

pub(super) fn type_id_of<F: 'static>(_: &F) -> std::any::TypeId {
    std::any::TypeId::of::<F>()
}

pub(super) fn fn_meta<F: 'static>(_: &F) -> (std::any::TypeId, bool) {
    (std::any::TypeId::of::<F>(), std::mem::size_of::<F>() != 0)
}

pub(super) fn wire_memoable(wire: Option<&LinkWire>, key: Option<u64>) -> bool {
    match wire {
        None => true,
        Some(w) => !w.captures || key.is_some(),
    }
}

impl Markdown {
    /// Called with a link's destination when it is clicked, or pressed with Enter or Space
    /// while focused. With a handler, links show a hand and a solid underline under the
    /// pointer and are Tab stops; without one they are styled text only. Shares its slot with
    /// [`Self::on_link_tx`] (the later call wins).
    pub fn on_link<S: 'static>(self, f: impl Fn(&mut S, &str) + 'static) -> Self {
        self.on_link_tx(move |s: &mut S, url, _| f(s, url))
    }
    /// [`Self::on_link`] with the [`Tx`] of the press, for a handler that opens a screen, scrolls,
    /// copies, or anchors a popover beside the activated link via [`Tx::link_rect`] in the same
    /// commit (an app's own `scheme:id` links, say). Replaces any earlier `on_link` or `on_link_tx`
    /// handler (the later call wins).
    pub fn on_link_tx<S: 'static>(mut self, f: impl Fn(&mut S, &str, &mut Tx) + 'static) -> Self {
        let (type_id, captures) = fn_meta(&f);
        let f = Rc::new(f);
        let f_call = f.clone();
        self.on_link_call = Some(Rc::new(move |any, url, tx| {
            if let Some(s) = any.downcast_mut::<S>() {
                f_call(s, url, tx);
            }
        }));
        self.on_link = Some(LinkWire {
            wire: Rc::new(move |e: El| {
                let f = f.clone();
                e.on_link(move |s: &mut S, url, tx| f(s, url, tx))
            }),
            type_id,
            captures,
        });
        self
    }
    /// Cache key for [`Self::on_link`] / [`Self::on_link_tx`]: pass everything a capturing
    /// handler depends on (such as a session or message ID) so settled blocks and chunks with
    /// links stay memoised across streaming tokens and rebuild only when the key changes.
    /// Non-capturing handlers stay memoised automatically without a key.
    pub fn on_link_key(mut self, key: impl Hash) -> Self {
        self.link_keys.on_link = Some(crate::syntax::hash_of(key));
        self
    }
    /// Called with a highlight's key ([`Highlight::key`], or [`Markdown::highlight_key`]`(index)`
    /// when unset) when it is clicked, or pressed with Enter or Space while focused.
    ///
    /// With a handler, each highlighted range becomes a pressable `button`-role inline span (a Tab
    /// stop with a hand cursor; dragging across it still selects text). A Markdown link inside a
    /// highlight still opens as a link. Works across prose, table cells, code blocks, and diff
    /// lines.
    pub fn on_highlight<S: 'static>(
        mut self,
        f: impl Fn(&mut S, &str, &mut Tx) + 'static,
    ) -> Self {
        let (type_id, captures) = fn_meta(&f);
        let f = Rc::new(f);
        self.on_highlight = Some(HighlightWire {
            wire: Rc::new(move |e: El, link_cb: Option<ErasedLinkCall>| {
                let f = f.clone();
                e.on_link(move |s: &mut S, id, tx| {
                    if let Some(key) = id.strip_prefix(HIGHLIGHT_LINK_PREFIX) {
                        f(s, key, tx);
                    } else if let Some(cb) = &link_cb {
                        cb(s, id, tx);
                    }
                })
            }),
            type_id,
            captures,
        });
        self
    }
    /// Cache key for [`Self::on_highlight`]: pass everything a capturing handler depends on so
    /// settled blocks with highlights stay memoised and rebuild only when the key changes.
    pub fn on_highlight_key(mut self, key: impl Hash) -> Self {
        self.link_keys.on_highlight = Some(crate::syntax::hash_of(key));
        self
    }
    /// Whether right-clicking (or pressing the context-menu key on) a Markdown link with a real
    /// address (`http:`, `https:`, `mailto:`) opens Rune's default Open Link / Copy Link
    /// context menu (`true` by default; see [`El::link_menu`](rune::El::link_menu)).
    ///
    /// Yields to [`Self::on_link_secondary`] and any ancestor [`El::on_secondary_press`](rune::El::on_secondary_press).
    /// Pass `false` to opt out while keeping plain selectable-text Copy.
    ///
    /// ```
    /// # use rune_kit_core::{Kit, Markdown};
    /// # struct App;
    /// # impl App { fn open(&mut self, _: &str) {} }
    /// # let kit = Kit::neutral(true);
    /// let _view = Markdown::new("See [Rune](https://example.com/rune).")
    ///     .on_link(|s: &mut App, url| s.open(url))
    ///     .link_menu(false)
    ///     .build(&kit);
    /// ```
    pub fn link_menu(mut self, on: bool) -> Self {
        self.link_menu = on;
        self
    }

    /// Called with a link's destination and the point (window points) when a right-click (or
    /// macOS control-click) lands on it: a menu for that link (Open, Copy Link). It takes the
    /// press from the menus of the elements around the Markdown, which still get right-clicks
    /// elsewhere in the text. Links show a hand and are Tab stops with this alone, too.
    pub fn on_link_secondary<S: 'static>(mut self, f: impl Fn(&mut S, &str, PointerPress, &mut Tx) + 'static) -> Self {
        let (type_id, captures) = fn_meta(&f);
        let f = Rc::new(f);
        self.on_link_secondary = Some(LinkWire {
            wire: Rc::new(move |e: El| {
                let f = f.clone();
                e.on_link_secondary(move |s: &mut S, url, p, tx| if !url.starts_with(HIGHLIGHT_LINK_PREFIX) { f(s, url, p, tx); })
            }),
            type_id,
            captures,
        });
        self
    }
    /// Cache key for [`Self::on_link_secondary`]: pass everything a capturing handler depends on
    /// so settled blocks and chunks with links stay memoised across streaming tokens and rebuild
    /// only when the key changes.
    pub fn on_link_secondary_key(mut self, key: impl Hash) -> Self {
        self.link_keys.on_link_secondary = Some(crate::syntax::hash_of(key));
        self
    }
    /// Called when the pointer enters, switches between, or leaves any rendered link (mirroring
    /// [`El::on_link_hover`]): `(Some(url), Some([left, top, width, height]))` in window points
    /// for the hit line box on enter or switch, and `(None, None)` when hover ends. Links show a
    /// hand, hover underline, and Tab stops with this alone, even without [`Self::on_link`] or
    /// [`Self::on_link_secondary`]. When moving directly between links in different blocks, the
    /// old block's leave runs before the new block's enter so a single state slot settles on the
    /// newly hovered link.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Runtime, col};
    /// # use rune_kit_core::{Kit, Markdown};
    /// # #[derive(Default)] struct S { hovered: Option<(String, [f32; 4])> }
    /// # fn view(_: &S, _: &mut Cx<S>) -> El {
    /// # let k = Kit::neutral(true);
    /// col().size(280.0, 80.0).child(
    ///     Markdown::new("Read the [docs](https://example.com/docs).")
    ///         .on_link_hover(|s: &mut S, url, rect, _| {
    ///             s.hovered = url.zip(rect).map(|(u, r)| (u.to_owned(), r));
    ///         })
    ///         .build(&k),
    /// )
    /// # }
    /// # let mut rt = Runtime::new(S::default(), view, (280.0, 80.0), Env::new(true, 1.0));
    /// # rt.frame(0.0);
    /// # let (x, y) = rt.find("https://example.com/docs").unwrap();
    /// # rt.pointer_move(x, y);
    /// # rt.frame(0.0);
    /// # assert_eq!(rt.state.hovered.as_ref().map(|(u, _)| u.as_str()), Some("https://example.com/docs"));
    /// ```
    pub fn on_link_hover<S: 'static>(
        mut self,
        f: impl Fn(&mut S, Option<&str>, Option<[f32; 4]>, &mut Tx) + 'static,
    ) -> Self {
        let (type_id, captures) = fn_meta(&f);
        let f = Rc::new(f);
        self.on_link_hover = Some(LinkWire {
            wire: Rc::new(move |e: El| {
                let f = f.clone();
                e.on_link_hover(move |s: &mut S, url, rect, tx| if url.is_some_and(|u| u.starts_with(HIGHLIGHT_LINK_PREFIX)) { f(s, None, None, tx); } else { f(s, url, rect, tx); })
            }),
            type_id,
            captures,
        });
        self
    }
    /// Cache key for [`Self::on_link_hover`]: pass everything a capturing handler depends on so
    /// settled blocks and chunks with links stay memoised across streaming tokens and rebuild
    /// only when the key changes.
    pub fn on_link_hover_key(mut self, key: impl Hash) -> Self {
        self.link_keys.on_link_hover = Some(crate::syntax::hash_of(key));
        self
    }
    /// A look for some links by destination. `f` returns `None` for the default look
    /// ([`MarkdownStyle::link`] with its underline, and an accent underline on hover), or
    /// `Some((resting, hover))`: the [`Span`] drawn over the link's text (colour, weight,
    /// `bg` with its padding, underline; its range is ignored, and emphasis, strong and inline
    /// code inside the link keep their styles over it) and the [`LinkPaint`] over it while
    /// hovered. Applies with or without a handler.
    pub fn link_style(mut self, f: impl Fn(&str) -> Option<(Span, LinkPaint)> + 'static) -> Self {
        self.link_look = Some(Rc::new(f));
        self
    }
    /// An inset border ring `(color, width_pt)` inside the rounded [`Span::bg`] of chosen links
    /// by destination (`None`: no ring). Stays on hover unless the link's hover [`LinkPaint`]
    /// sets its own [`LinkPaint::ring`]. Applies with or without a handler.
    /// Links without a background draw no resting ring; use [`Self::link_style`] to set one.
    pub fn link_ring(mut self, f: impl Fn(&str) -> Option<(Color, f32)> + 'static) -> Self {
        self.link_ring = Some(Rc::new(f));
        self
    }
    /// A tooltip for links by destination (`None`: none), shown after the hover delay while
    /// the pointer rests on the link ([`Link::help`]): where it goes, say. Links take it only
    /// with a handler ([`Self::on_link`], [`Self::on_link_secondary`], or [`Self::on_link_hover`]).
    pub fn link_help(mut self, f: impl Fn(&str) -> Option<String> + 'static) -> Self {
        let tid = type_id_of(&f);
        self.link_help = Some((Rc::new(f), tid));
        self
    }
    /// Cache key for [`Self::link_help`]: pass everything the tooltip callback depends on beyond
    /// the URL (such as the UI locale or revision) so settled blocks and chunks with links stay
    /// memoised without re-querying every URL per frame, rebuilding only when the key changes.
    pub fn link_help_key(mut self, key: impl Hash) -> Self {
        self.link_keys.link_help = Some(crate::syntax::hash_of(key));
        self
    }
    /// Which link destinations render as links (`true` keeps the link; `false` draws its label
    /// as plain text). Called with every destination: written (inline, reference, `<…>`),
    /// autolinked, matched by [`Self::text_links`], or named by [`Self::code_link`]. A refused link keeps its emphasis and inline
    /// code, draws without link styling, rings or icons, takes no press, secondary press, hover,
    /// context menu or [`Self::link_help`] tooltip, is not a Tab stop, and has no `link` role.
    /// Applies with or without a handler; without this, every destination is a link.
    ///
    /// ```
    /// # use rune_kit_core::{Kit, Markdown};
    /// # struct App;
    /// # impl App { fn open(&mut self, _: &str) {} }
    /// # let kit = Kit::neutral(true);
    /// let _view = Markdown::new("[site](https://example.com), [hosts](file:///etc/hosts)")
    ///     .link_targets(|url| url.starts_with("https:") || url.starts_with("http:"))
    ///     .on_link(|s: &mut App, url| s.open(url))
    ///     .build(&kit);
    /// ```
    pub fn link_targets(mut self, f: impl Fn(&str) -> bool + 'static) -> Self {
        self.link_targets = Some(Rc::new(f));
        self
    }
    /// Inline code that names something to open, as Desktop's Markdown draws a path to a file
    /// that exists (markdown.tsx markInlineCode, markdown.css
    /// code[data-inline-code-kind="path"]):  maps the code's text to a link destination, or
    /// None to leave it code. Such code keeps its font but draws in color without its chip,
    /// and is a link, underlined in color at 40% under the pointer. Code already in a link
    /// stays the link's.
    pub fn code_link(mut self, color: Color, f: impl Fn(&str) -> Option<String> + 'static) -> Self {
        self.code_link = Some((Rc::new(f), color));
        self
    }
    /// Draws chosen links as rounded inline pills (with an optional leading full-colour
    /// [`Pixels`](rune::Pixels) image inside the chip, matching [`El::pill`] and
    /// [`El::pill_with_image`]) by destination (`None`: draw as a regular link).
    ///
    /// Matched links render as pills in place of [`MarkdownStyle::link_icons`],
    /// [`Self::link_style`] and [`Self::link_ring`], and work for any link scheme (not only
    /// `http:` / `https:`), while keeping link click ([`Self::on_link`]), secondary press
    /// ([`Self::on_link_secondary`]), hover ([`Self::on_link_hover`]), tooltips
    /// ([`Self::link_help`]), keyboard focus, accessibility, selection and copy. Links refused
    /// by [`Self::link_targets`] never invoke this callback.
    ///
    /// Pair with [`Self::link_pill_key`] when the closure captures changing state (such as a
    /// loaded-logo revision counter) so settled blocks and chunks stay memoised across
    /// streaming tokens.
    ///
    /// ```
    /// # use rune::{Color, PillStyle, Pixels};
    /// # use rune_kit_core::{Kit, Markdown};
    /// # let chip = Color::WHITE.alpha(0.12);
    /// # let border = Color::WHITE.alpha(0.24);
    /// # let logo = Pixels::new();
    /// # let kit = Kit::neutral(true);
    /// let _view = Markdown::new("[Gmail](plugin:gmail) get me my recent emails")
    ///     .link_pill(move |url| {
    ///         (url == "plugin:gmail").then(|| {
    ///             (PillStyle::new().bg(chip).ring(border, 1.0).radius(999.0), Some(logo.clone()))
    ///         })
    ///     })
    ///     .build(&kit);
    /// ```
    pub fn link_pill(
        mut self,
        f: impl Fn(&str) -> Option<(rune::PillStyle, Option<rune::Pixels>)> + 'static,
    ) -> Self {
        let tid = type_id_of(&f);
        self.link_pill = Some((Rc::new(f), tid));
        self
    }
    /// Cache key for [`Self::link_pill`]: pass everything the pill callback depends on beyond
    /// the URL (such as a loaded-logo revision counter or theme revision) so settled blocks,
    /// table rows and chunks with links stay memoised without re-querying every URL per frame,
    /// rebuilding only when the key changes.
    pub fn link_pill_key(mut self, key: impl Hash) -> Self {
        self.link_keys.link_pill = Some(crate::syntax::hash_of(key));
        self
    }
}

pub(super) fn is_link_pill(
    pills: &[(usize, usize, rune::PillStyle, Option<rune::Pixels>)],
    a: usize,
    b: usize,
) -> bool {
    !pills.is_empty() && pills.binary_search_by_key(&(a, b), |p| (p.0, p.1)).is_ok()
}

pub(super) fn apply_link_pills(
    mut e: El,
    pills: &[(usize, usize, rune::PillStyle, Option<rune::Pixels>)],
) -> El {
    for (a, b, style, image) in pills {
        e = match image {
            Some(pixels) => e.pill_with_image(*a..*b, *style, pixels.clone()),
            None => e.pill(*a..*b, *style),
        };
    }
    e
}

fn find_link_url(links: &[(usize, usize, String)], a: usize, b: usize) -> Option<&str> {
    let idx = links.partition_point(|l| (l.0, l.1) < (a, b));
    links.get(idx).filter(|l| (l.0, l.1) == (a, b)).map(|l| l.2.as_str())
}

/// Whether any link in sorted, disjoint `links` overlaps byte range `a..b` (`O(log M)`).
#[inline]
pub(super) fn links_overlap(links: &[(usize, usize, String)], a: usize, b: usize) -> bool {
    if links.is_empty() {
        return false;
    }
    let idx = links.partition_point(|l| l.0 < b);
    idx > 0 && a < links[idx - 1].1
}

/// Whether link `a..b` is an autolinked URL inside an inline code span (not a
/// [`Markdown::code_link`] and not an enclosing outer link like `` [`code`](url) ``).
#[inline]
pub(super) fn is_inline_code_autolink(
    code_spans: &link_icon::CodeSpans,
    a: usize,
    b: usize,
    code_ranges: &[(usize, usize)],
) -> bool {
    code_spans.contains(a, b) && code_ranges.binary_search(&(a, b)).is_err()
}

impl Renderer<'_> {
    /// `inl` with [`Markdown::code_link`] destinations added and destinations refused by
    /// [`Markdown::link_targets`] removed from both `links` and `Style::Link` spans, together
    /// with the sorted `(start, end)` byte ranges actually added by `code_link`.
    pub(super) fn resolve_links_with_code<'a>(
        &self,
        inl: &'a Inline,
    ) -> (std::borrow::Cow<'a, Inline>, Vec<(usize, usize)>) {
        if self.code_link.is_none() && self.link_targets.is_none() {
            return (std::borrow::Cow::Borrowed(inl), Vec::new());
        }
        let allow = |url: &str| self.link_targets.as_ref().is_none_or(|f| f(url));
        let found: Vec<(usize, usize, String)> = match &self.code_link {
            Some((f, _)) => inl
                .spans
                .iter()
                .filter(|&&(a, b, st)| {
                    let (a, b) = (a as usize, b as usize);
                    matches!(st, Style::Code) && !links_overlap(&inl.links, a, b)
                })
                .filter_map(|&(a, b, _)| {
                    let (a, b) = (a as usize, b as usize);
                    f(inl.text[a..b].trim()).filter(|u| allow(u)).map(|url| (a, b, url))
                })
                .collect(),
            None => Vec::new(),
        };
        let keep: Option<Vec<bool>> = self.link_targets.as_ref().filter(|_| !inl.links.is_empty()).map(|f| {
            inl.links.iter().map(|(_, _, url)| f(url)).collect()
        });
        let dropped_any = keep.as_ref().is_some_and(|k| k.iter().any(|&ok| !ok));
        if found.is_empty() && !dropped_any {
            return (std::borrow::Cow::Borrowed(inl), Vec::new());
        }
        let mut out = inl.clone();
        if let Some(keep) = keep
            && dropped_any
        {
            let mut li = 0;
            out.links.retain(|_| {
                let ok = keep[li];
                li += 1;
                ok
            });
            out.spans.retain(|sp| !matches!(sp.2, Style::Link) || find_link_url(&out.links, sp.0 as usize, sp.1 as usize).is_some());
        }
        let mut code_ranges = Vec::with_capacity(found.len());
        if !found.is_empty() {
            for (a, b, url) in found {
                if push_span(&mut out.spans, a, b, Style::Link) {
                    out.links.push((a, b, url));
                    code_ranges.push((a, b));
                }
            }
            rune_core::sort::small_sort_unstable_by(&mut code_ranges, |a, b| a < b);
            rune_core::sort::small_sort_unstable_by(&mut out.links, |a, b| (a.0, a.1) < (b.0, b.1));
            let mut k = 0;
            for sp in &mut out.spans {
                if matches!(sp.2, Style::Link) && k < out.links.len() {
                    if let (Ok(a), Ok(b)) = (u32::try_from(out.links[k].0), u32::try_from(out.links[k].1)) {
                        (sp.0, sp.1) = (a, b);
                    }
                    k += 1;
                }
            }
        }
        (std::borrow::Cow::Owned(out), code_ranges)
    }

    /// `inl` with [`Markdown::code_link`] destinations added and destinations refused by
    /// [`Markdown::link_targets`] removed from both `links` and `Style::Link` spans.
    #[cfg(test)]
    pub(super) fn resolve_links<'a>(&self, inl: &'a Inline) -> std::borrow::Cow<'a, Inline> {
        self.resolve_links_with_code(inl).0
    }

    /// The colour of the code link over `a..b`, when that range is one.
    pub(super) fn code_link_color_in(
        &self,
        a: usize,
        b: usize,
        code_ranges: &[(usize, usize)],
        links: &[(usize, usize, String)],
    ) -> Option<Color> {
        let (_, color) = self.code_link.as_ref()?;
        (code_ranges.binary_search(&(a, b)).is_ok() && find_link_url(links, a, b).is_some()).then_some(*color)
    }

    pub(super) fn link_span_in(
        &self,
        a: usize,
        b: usize,
        inl: &Inline,
        code_ranges: &[(usize, usize)],
        code_spans: &link_icon::CodeSpans,
    ) -> Span {
        if let Some(color) = self.code_link_color_in(a, b, code_ranges, &inl.links) {
            return Span { color: Some(color), ..Span::new(a, b) };
        }
        let s = &self.s;
        let url = find_link_url(&inl.links, a, b);
        if let Some((own, _)) = self.link_look.as_ref().and_then(|look| url.and_then(|u| look(u))) {
            Span { start: a as u32, end: b as u32, ..own }
        } else if is_inline_code_autolink(code_spans, a, b, code_ranges) {
            Span::new(a, b)
        } else {
            Span { color: Some(s.accent), underline: Some(s.link_underline), ..Span::new(a, b) }
        }
    }

    /// Resolves [`Markdown::link_pill`] once per link in `inl` (sorted by `(start, end)`).
    pub(super) fn resolve_link_pills(&self, inl: &Inline) -> ResolvedLinkPills {
        let Some((f, _)) = &self.link_pill else { return Vec::new() };
        if inl.links.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for (a, b, url) in &inl.links {
            if *a >= *b
                || *b > inl.text.len()
                || !inl.text.is_char_boundary(*a)
                || !inl.text.is_char_boundary(*b)
            {
                continue;
            }
            if let Some((style, image)) = f(url) {
                out.push((*a, *b, style, image));
            }
        }
        out
    }

    /// Adjusts table cell `(min, max)` content widths for links drawn as pills by
    /// [`Markdown::link_pill`].
    pub(super) fn link_pill_content_widths(
        &self,
        resolved: &Inline,
        spans: &[Span],
        pills: &[(usize, usize, rune::PillStyle, Option<rune::Pixels>)],
        font: TextStyle,
        (min, max): (f32, f32),
    ) -> (f32, f32) {
        if pills.is_empty() {
            return (min, max);
        }
        let mut max = max;
        let mut widest = 0.0f32;
        for (a, b, style, image) in pills {
            // Text shaping rounds `lead * scale` and `trail * scale` independently
            // (`rune-text::layout::shape_styles`), adding up to 0.5 device px per side
            // (1.0 pt total at 1x) when non-zero.
            let raw_extra = style.extra_width(font.size, image.is_some());
            let extra = if raw_extra > 0.0 && raw_extra.is_finite() { raw_extra + 1.0 } else { 0.0 };
            if extra > 0.0 {
                max += extra;
            }
            let label_w = resolved.text.get(*a..*b).map_or(0.0, |t| {
                let (rs, re) = (*a as u32, *b as u32);
                let sub: Vec<Span> = spans
                    .iter()
                    .filter(|sp| sp.start < re && rs < sp.end)
                    .map(|sp| Span {
                        start: sp.start.max(rs) - rs,
                        end: sp.end.min(re) - rs,
                        ..sp.clone()
                    })
                    .collect();
                let w = rune::text::measure(t, &sub, font, None).0;
                if w.is_finite() { w.max(0.0) } else { 0.0 }
            });
            widest = widest.max(label_w + extra);
        }
        let max = max.max(widest);
        (min.min(max).max(widest), max)
    }

    /// The single place a link press is connected: each of `inl.links` (already resolved via
    /// [`Self::resolve_links_with_code`]) becomes a pressable span of `e` (the text element
    /// holding it) reporting its destination.
    pub(super) fn wire_link_resolved(
        &self,
        mut e: El,
        inl: &Inline,
        code_ranges: &[(usize, usize)],
        link_pills: &[(usize, usize, rune::PillStyle, Option<rune::Pixels>)],
        highlights: Vec<rune::text::TextHighlight>,
    ) -> El {
        if let Some(ring) = self.link_ring.as_ref().filter(|_| !inl.links.is_empty()) {
            for (a, b, url) in &inl.links {
                if is_link_pill(link_pills, *a, *b) {
                    continue;
                }
                if let Some((color, width)) = ring(url) {
                    e = e.span_ring(*a, *b, color, width);
                }
            }
        }
        if inl.links.is_empty()
            || (self.on_link.is_none() && self.on_link_secondary.is_none() && self.on_link_hover.is_none())
        {
            return self.apply_highlight_strikes_and_links(e, &highlights, false).text_highlights(highlights);
        }
        let default = match self.s.link_hover {
            Some(c) => LinkPaint::new().color(c).underline(c),
            None => LinkPaint::new().underline(self.s.accent),
        };
        let help = |url: &str| self.link_help.as_ref().and_then(|(f, _)| f(url)).unwrap_or_default();
        let code_spans = link_icon::CodeSpans::from_inline(inl);
        let hover_at = |a: usize, b: usize, url: &str| {
            if is_link_pill(link_pills, a, b) {
                return LinkPaint::new();
            }
            if let Some(c) = self.code_link_color_in(a, b, code_ranges, &inl.links) {
                return LinkPaint::new().underline(c.alpha(0.4));
            }
            if let Some((_, paint)) = self.link_look.as_ref().and_then(|f| f(url)) {
                return paint;
            }
            if is_inline_code_autolink(&code_spans, a, b, code_ranges) {
                let c = self.s.link_hover.unwrap_or(self.s.accent);
                return LinkPaint::new().color(c).underline(c);
            }
            default
        };
        let e = inl.links.iter().fold(e, |e, (a, b, url)| e.link(Link::new(*a..*b, url.clone()).hover(hover_at(*a, *b, url)).help(help(url))));
        let e = if self.link_menu { e } else { e.link_menu(false) };
        let e = match &self.on_link { Some(w) => (w.wire)(e), None => e };
        let e = match &self.on_link_secondary { Some(w) => (w.wire)(e), None => e };
        let e = match &self.on_link_hover { Some(w) => (w.wire)(e), None => e };
        self.apply_highlight_strikes_and_links(e, &highlights, true).text_highlights(highlights)
    }

    fn highlight_match(&self, key: &str) -> Option<bool> {
        let mut found = false;
        for (idx, (_, hl)) in self.highlights.iter().enumerate() {
            if hl.resolved_key_matches(idx, key) {
                if hl.is_strike() {
                    return Some(true);
                }
                found = true;
            }
        }
        found.then_some(false)
    }

    /// Applies [`Highlight::strike`] decorations and, when [`Markdown::on_highlight`] is set,
    /// attaches pressable `button`-role [`Link`] spans for each [`Markdown::highlights`] range in
    /// `highlights` (coalescing overlapping or touching fragments of the same key into one Tab
    /// stop). Call after attaching real Markdown links so a link inside a highlight wins
    /// hit-testing.
    pub(super) fn apply_highlight_strikes_and_links(
        &self,
        mut e: El,
        highlights: &[rune::text::TextHighlight],
        has_links: bool,
    ) -> El {
        if highlights.is_empty()
            || self.highlights.is_empty()
            || (self.on_highlight.is_none() && !self.highlights.iter().any(|(_, h)| h.is_strike()))
        {
            return e;
        }
        let want_links = self.on_highlight.is_some();
        let mut pressable: Vec<(usize, usize, &str)> = Vec::new();
        for th in highlights {
            let Some(key) = th.key.as_ref().map(|k| k.as_str()) else { continue };
            let r = th.range();
            if r.start >= r.end {
                continue;
            }
            let Some(strike) = self.highlight_match(key) else { continue };
            if strike {
                e = e.strike(r.start, r.end, th.fg);
            }
            if want_links {
                if let Some(prev) = pressable
                    .iter_mut()
                    .find(|(a, b, k)| *k == key && r.start <= *b && *a <= r.end)
                {
                    prev.0 = prev.0.min(r.start);
                    prev.1 = prev.1.max(r.end);
                } else {
                    pressable.push((r.start, r.end, key));
                }
            }
        }
        if let Some(hw) = &self.on_highlight
            && !pressable.is_empty()
        {
            for (a, b, key) in pressable {
                e = e.link(Link::new(a..b, format!("{HIGHLIGHT_LINK_PREFIX}{key}")).role("button"));
            }
            let link_cb = if has_links { self.on_link_call.clone() } else { None };
            e = (hw.wire)(e, link_cb);
        }
        e
    }

    /// Whether blocks or chunks containing links can be memoised: non-capturing link handlers
    /// qualify automatically, while capturing handlers require an explicit `*_key`.
    pub(super) fn can_memo_links(&self, has_links: bool) -> bool {
        !has_links
            || (wire_memoable(self.on_link.as_ref(), self.link_keys.on_link)
                && wire_memoable(self.on_link_secondary.as_ref(), self.link_keys.on_link_secondary)
                && wire_memoable(self.on_link_hover.as_ref(), self.link_keys.on_link_hover))
    }

    /// Whether any per-URL link callback lacks an explicit memo key and must be queried per URL
    /// (preventing chunk-level memoisation of link-bearing chunks).
    pub(super) fn has_unkeyed_link_url_callbacks(&self) -> bool {
        self.link_look.is_some()
            || self.link_ring.is_some()
            || (self.link_help.is_some() && self.link_keys.link_help.is_none())
            || (self.s.link_icon.is_some()
                && self.link_favicon.is_some()
                && self.link_keys.link_favicon.is_none())
            || (self.link_mark.is_some() && self.link_keys.link_mark.is_none())
            || (self.link_pill.is_some() && self.link_keys.link_pill.is_none())
    }

    /// Mixes link handler identities and explicit link callback keys into a link-bearing block
    /// or chunk memo digest.
    pub(super) fn hash_link_keys(&self, h: &mut memo::PairHasher) {
        (
            self.on_link.as_ref().map(|w| (w.type_id, self.link_keys.on_link)),
            self.on_link_secondary.as_ref().map(|w| (w.type_id, self.link_keys.on_link_secondary)),
            self.on_link_hover.as_ref().map(|w| (w.type_id, self.link_keys.on_link_hover)),
            self.link_help.as_ref().map(|(_, tid)| self.link_keys.link_help.map(|k| (*tid, k))),
            self.s
                .link_icon
                .and_then(|_| self.link_favicon.as_ref())
                .map(|(_, tid)| self.link_keys.link_favicon.map(|k| (*tid, k))),
            self.link_mark
                .as_ref()
                .map(|(_, tid)| self.link_keys.link_mark.map(|k| (*tid, k))),
            self.link_pill
                .as_ref()
                .map(|(_, tid)| self.link_keys.link_pill.map(|k| (*tid, k))),
        )
            .hash(h);
    }
}

#[cfg(test)]
#[path = "links_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "link_pill_tests.rs"]
mod link_pill_tests;
