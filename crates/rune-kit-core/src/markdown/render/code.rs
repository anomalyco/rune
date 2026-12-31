//! Monospace and fenced blocks: code blocks, syntax spans, diff fences, Mermaid diagrams, and
//! deeply nested plain tails.

mod overflow;

use super::super::*;
use super::Renderer;
pub(in crate::markdown) use overflow::{VerifiedCodeStream, VerifiedStream, code_overflows};
#[cfg(test)]
use overflow::{test_overflow_cache_counts, test_rest_code_caches};

/// Shell languages, which [`MarkdownStyle::shell_code`] styles apart (`markdown.tsx`'s list).
const SHELLS: [&str; 7] = ["bash", "sh", "shell", "zsh", "fish", "console", "terminal"];
/// Plain-text fence names, which [`MarkdownStyle::plain_code_text`] colours as a fence with none.
const PLAIN_TEXT: [&str; 4] = ["text", "txt", "plain", "plaintext"];

const DIFF_LINE_MEMO_TAG: u8 = 10;
const DIFF_LINE_MEMO_MIN: usize = 32;

/// Static diff line keys `"l0"`..`"l63"` to avoid `format!("l{n}")` heap allocations.
const DIFF_LINE_KEYS: [&str; 64] = [
    "l0", "l1", "l2", "l3", "l4", "l5", "l6", "l7",
    "l8", "l9", "l10", "l11", "l12", "l13", "l14", "l15",
    "l16", "l17", "l18", "l19", "l20", "l21", "l22", "l23",
    "l24", "l25", "l26", "l27", "l28", "l29", "l30", "l31",
    "l32", "l33", "l34", "l35", "l36", "l37", "l38", "l39",
    "l40", "l41", "l42", "l43", "l44", "l45", "l46", "l47",
    "l48", "l49", "l50", "l51", "l52", "l53", "l54", "l55",
    "l56", "l57", "l58", "l59", "l60", "l61", "l62", "l63",
];

#[inline]
fn diff_line_key(n: usize) -> std::borrow::Cow<'static, str> {
    match DIFF_LINE_KEYS.get(n) {
        Some(&s) => std::borrow::Cow::Borrowed(s),
        None => std::borrow::Cow::Owned(format!("l{n}")),
    }
}

#[cfg(test)]
thread_local! {
    static DIFF_LINE_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(in crate::markdown) fn reset_diff_line_builds() {
    DIFF_LINE_BUILDS.set(0);
}

#[cfg(test)]
pub(in crate::markdown) fn diff_line_builds() -> usize {
    DIFF_LINE_BUILDS.get()
}

#[inline]
fn note_diff_line_build() {
    #[cfg(test)]
    DIFF_LINE_BUILDS.set(DIFF_LINE_BUILDS.get() + 1);
}

/// Prepares `code`, `spans`, and `highlights` for rich rendering in `style`, returning
/// `(shown_text, spans, highlights, uncopied_pad_ranges)`.
///
/// Monospace styles (or inputs without tabs) keep `spans` and its [`rune::text::SpanProof`]
/// intact. Non-monospace styles containing tabs pad each tab with uncopied spaces to the next
/// four-column stop and remap byte offsets via [`rune::text::CertifiedSpans::remap_ranges`],
/// invalidating the pre-shift proof.
fn prepare_code_spans<'a>(
    code: &'a str,
    mut spans: rune::text::CertifiedSpans,
    mut highlights: Vec<TextHighlight>,
    style: TextStyle,
) -> (
    std::borrow::Cow<'a, str>,
    rune::text::CertifiedSpans,
    Vec<TextHighlight>,
    Vec<(usize, usize)>,
) {
    if matches!(style.family, Family::Mono | Family::SystemMono) || !code.contains('\t') {
        return (std::borrow::Cow::Borrowed(code), spans, highlights, Vec::new());
    }
    let mut shown = String::with_capacity(code.len() + code.len() / 8);
    // (source byte, shown byte, pad, padding so far including this tab's)
    let mut tabs: Vec<(usize, usize, usize, usize)> = Vec::new();
    let mut col = 0;
    for (i, c) in code.char_indices() {
        if c == '\t' {
            let pad = 3 - col % 4;
            let total = tabs.last().map_or(0, |t| t.3) + pad;
            tabs.push((i, shown.len(), pad, total));
            shown.push('\t');
            shown.extend(std::iter::repeat_n(' ', pad));
            col += pad + 1;
            continue;
        }
        col = if c == '\n' { 0 } else { col + 1 };
        shown.push(c);
    }
    let shift = |b: u32| match tabs.partition_point(|t| (t.0 as u32) < b) {
        0 => b,
        n => b + tabs[n - 1].3 as u32,
    };
    spans.remap_ranges(|start, end| (shift(start), shift(end)));
    for hl in &mut highlights {
        (hl.start, hl.end) = (shift(hl.start), shift(hl.end));
    }
    let uncopied = tabs.into_iter().map(|t| (t.1 + 1, t.1 + 1 + t.2)).collect();
    (std::borrow::Cow::Owned(shown), spans, highlights, uncopied)
}

/// Code as rich text with `spans` and `highlights` (byte ranges of `code`). Text layout widens
/// tabs in a monospace `style` to four-column stops itself; in any other family it draws a tab
/// as one space, so each tab is padded with uncopied spaces to the next stop: lines line up and a
/// copy still gets the tab.
fn tabbed(
    renderer: &Renderer<'_>,
    code: &str,
    spans: rune::text::CertifiedSpans,
    highlights: Vec<TextHighlight>,
    style: TextStyle,
) -> El {
    let (shown, spans, highlights, uncopied) = prepare_code_spans(code, spans, highlights, style);
    let base = renderer
        .apply_highlight_strikes_and_links(El::rich_certified(shown, spans), &highlights, false)
        .text_highlights(highlights);
    uncopied.into_iter().fold(base, |el, (start, end)| el.uncopied(start..end))
}

/// Returns `source`'s non-empty trimmed fence language tag, if any.
pub(super) fn code_lang(source: Option<&Source>) -> Option<&str> {
    source.and_then(|src| src.lang.as_deref()).map(str::trim).filter(|l| !l.is_empty())
}

/// Wraps `card` in a named `role="group"` container when `source` names a non-empty trimmed
/// language tag, since WAI-ARIA 1.2 prohibits naming `role="code"` directly.
pub(super) fn wrap_code_lang(card: El, source: Option<&Source>) -> El {
    match code_lang(source) {
        Some(lang) => col().role("group").label(lang).w_full().child(card),
        None => card,
    }
}

impl Renderer<'_> {
    pub(in crate::markdown) fn wrap_code_default(&self) -> bool {
        self.code_frame.as_ref().is_some_and(|w| w.wrap_default)
    }

    pub(in crate::markdown) fn wraps_code(&self, index: usize, code: &str) -> bool {
        match self.code_frame.as_ref().and_then(|w| w.wrap.as_ref()) {
            Some(f) => f(index, code),
            None => self.wrap_code_default(),
        }
    }

    pub(in crate::markdown) fn code(&self, code: &str, source: Option<&Source>, map: Option<&SpanMap>, wrapped: bool) -> El {
        if self.scroll_wide {
            self.code_card(code, source, map, wrapped, true)
        } else {
            wrap_code_lang(self.code_card(code, source, map, wrapped, false), source)
        }
    }

    pub(super) fn code_card(&self, code: &str, source: Option<&Source>, map: Option<&SpanMap>, wrapped: bool, inline_lang: bool) -> El {
        let s = &self.s;
        let highlights = self.text_highlights_for(code, map);
        let shell = s.shell.filter(|_| source.and_then(|src| src.lang.as_deref()).is_some_and(|l| SHELLS.iter().any(|sh| l.eq_ignore_ascii_case(sh))));
        let plain = source.and_then(|src| src.lang.as_deref()).is_none_or(|l| PLAIN_TEXT.iter().any(|p| l.eq_ignore_ascii_case(p)));
        let (fill, border, ink) = match shell {
            Some(sh) => (sh.fill, sh.border, sh.text),
            None if plain => (s.code_block_fill, s.code_block_border, s.plain_code_text.or(s.code_text).unwrap_or(s.text)),
            None => (s.code_block_fill, s.code_block_border, s.code_text.unwrap_or(s.text)),
        };
        let verified = self.verified_syntax_stream(code, source, map);
        let needs_tab_pad = !matches!(s.code_block.family, Family::Mono | Family::SystemMono) && code.contains('\t');
        let body = if shell.is_some() {
            tabbed(self, code, rune::text::CertifiedSpans::new(), highlights, s.code_block)
        } else if !needs_tab_pad && let Some(spans) = self.shared_syntax_spans(code, source, verified) {
            self.apply_highlight_strikes_and_links(spans.apply_to_el(rich(code, Vec::new())), &highlights, false).text_highlights(highlights)
        } else {
            let spans = self.certified_syntax_spans_with(code, source, verified);
            tabbed(self, code, spans, highlights, s.code_block)
        }
        .font(s.code_block)
        .color(ink)
        .mono_tab_columns(self.mono_tab_columns)
        .word_break(self.word_break)
        .by_line();
        // Under `scroll_wide`, unwrapped code sits inside `scroll_x()` with unconstrained width
        // (`max_width = None`), so `wrap_anywhere().wrap_greedy()` has zero effect while unwrapped
        // and keeps `shape_key`/`style_key` identical across wrap toggles so already-shaped lines
        // rebreak in place without reshaping.
        // A wrapped line's continuations align with the line's own leading whitespace (no extra
        // columns), matching code editors' default: indented code stays inside its block while
        // column-0 lines and plain-text fences wrap flush left. Layout only: the text, selection,
        // copy and span offsets are unchanged, and the indent is outside `shape_key`, so toggling
        // wrap still rebreaks shaped lines in place.
        let body = if wrapped {
            body.wrap_anywhere().wrap_greedy().hanging_indent_leading_whitespace(0)
        } else if self.scroll_wide {
            body.wrap_anywhere().wrap_greedy()
        } else if self.wrap_anywhere {
            body.wrap_anywhere()
        } else {
            body
        };
        let body = self.with_reveal(body).copy_breaks(2, 2);
        // The 0.5 pt hairline paints over the card's edge without taking layout width (it still
        // clips scrolled lines inside it), so the text gets the same inner width at every scale:
        // a border snapped to one device pixel per side would cost 2 pt at 1x and 1 pt at 2x, and
        // wrap the same line at one scale but not another.
        // Code reads left to right in any document, as `markdown.css` isolates it.
        // When `inline_lang && self.scroll_wide`, place the named `group` on `frame` and
        // `role("code")` on the padded inner box (not `scroll`, which web page mode emits as
        // `scroll_x`) so `b{i}/scroll` stays directly under the block key with no extra wrapper.
        let group_lang = if inline_lang && self.scroll_wide { code_lang(source) } else { None };
        let frame = match group_lang {
            Some(lang) => col().role("group").label(lang),
            None => col().role("code"),
        };
        let frame = frame.dir(rune::Direction::Ltr).w_full().radius(s.code_block_radius).clip_rounded(s.code_block_radius).fill(fill).border(0.5, border);
        let frame = if self.has_streaming_motion() { frame.growth_card(0.0, 36.0) } else { frame };
        if self.scroll_wide {
            // Keep `frame -> scroll -> pad -> body` (or `frame -> scroll-scroll-area -> scroll ->
            // pad -> body` when `code_bar` is configured) in both states so toggling wrap keeps
            // `body`'s `NodeId` (preventing word-reveal replay and selection loss), while leaving
            // the unwrapped tree identical when `code_bar` is `None`.
            let viewport = if wrapped {
                col().key("scroll").w_full()
            } else {
                let v = col().key("scroll").w_full().scroll_x();
                if s.wide_fade > 0.0 { v.scroll_edge_fade(s.wide_fade) } else { v }
            };
            let inner = col().px(s.code_block_pad[0]).py(s.code_block_pad[1]);
            let inner = if group_lang.is_some() { inner.role("code") } else { inner };
            let inner = if wrapped {
                inner.w_full().child(self.select(body.w_full()))
            } else {
                inner.child(self.select(body))
            };
            let viewport = viewport.child(inner);
            let content = match s.code_bar {
                Some(_) if wrapped => {
                    let (_, _, outer, viewport) = viewport.wrap_scroll_area(("markdown/code", 0, 0));
                    outer.child(viewport)
                }
                Some(bar) => crate::ScrollBar::scroll_bar_styled(viewport, bar.horizontal()),
                None => viewport,
            };
            return frame.child(content);
        }
        frame.px(s.code_block_pad[0]).py(s.code_block_pad[1]).child(self.select(body.w_full()))
    }

    /// Returns a verified append-only syntax stream key when `code` is a contiguous verbatim slice
    /// of a top-level code block within `self.verified_stream` (matching `VerifiedCodeStream`).
    fn verified_syntax_stream(
        &self,
        code: &str,
        source: Option<&Source>,
        map: Option<&SpanMap>,
    ) -> Option<crate::syntax::VerifiedSyntaxStream> {
        let flow = self.flow.get();
        let stream = self.verified_stream.filter(|_| {
            self.streaming
                && self.highlighter.is_builtin()
                && flow.lists == 0
                && !flow.quoted
                && source.is_some_and(|s| s.open && s.verbatim)
                && !code.is_empty()
        })?;
        let ([e], true) = map.map(|m| (m.0.as_slice(), m.1.is_empty()))? else {
            return None;
        };
        if e.out_start != 0 || e.out_end as usize != code.len() || e.src_len() != e.out_len() {
            return None;
        }
        let Dialect {
            autolink, autolink_code, hard_breaks, html_as_text, html_breaks,
            math_allow_suffix, alerts, details, footnotes,
        } = stream.dialect;
        let flags = u16::from(autolink)
            | (u16::from(autolink_code) << 1)
            | (u16::from(hard_breaks) << 2)
            | (u16::from(html_as_text) << 3)
            | (u16::from(math_allow_suffix) << 4)
            | (u16::from(stream.streaming) << 5)
            | (u16::from(alerts) << 6)
            | (u16::from(details) << 7)
            | (u16::from(html_breaks) << 8)
            | (u16::from(footnotes) << 9);
        Some(crate::syntax::VerifiedSyntaxStream {
            source_id: stream.source_id,
            epoch: stream.epoch,
            src_start: e.src_start,
            flags,
        })
    }

    /// Certified themed [`rune::SharedSpans`] for `code` in a single `SHARED_SPAN_CACHE` lookup
    /// for settled fences, or a single incremental streaming lookup returning certified
    /// `ColorSharedVec` / `SharedCertifiedVec` so [`code_card`](Self::code_card) attaches via
    /// [`rune::SharedSpans::apply_to_el`] with zero re-verification scans on hits.
    fn shared_syntax_spans(
        &self,
        code: &str,
        source: Option<&Source>,
        verified: Option<crate::syntax::VerifiedSyntaxStream>,
    ) -> Option<rune::SharedSpans> {
        let src = source.filter(|_| self.s.highlight)?;
        let lang = src.lang.as_deref();
        #[cfg(feature = "syntax")]
        if self.highlighter.is_builtin() && !lang.is_some_and(crate::syntax::known) {
            return Some(rune::SharedSpans::EMPTY);
        }
        #[cfg(not(feature = "syntax"))]
        if self.highlighter.is_builtin() {
            return Some(rune::SharedSpans::EMPTY);
        }
        let prefix = code.get(..src.coloured)?;
        if prefix.is_empty() {
            return Some(rune::SharedSpans::EMPTY);
        }
        if self.streaming && src.open {
            Some(self.highlighter.shared_spans_streaming(lang, prefix, &self.s.syntax, 0, verified))
        } else {
            Some(self.highlighter.shared_certified_spans(lang, prefix, &self.s.syntax, 0))
        }
    }

    #[cfg(all(test, feature = "syntax"))]
    fn themed_syntax_spans(&self, code: &str, source: Option<&Source>, verified: Option<crate::syntax::VerifiedSyntaxStream>) -> Option<crate::syntax::ThemedSpans> {
        let src = source.filter(|_| self.s.highlight)?;
        let lang = src.lang.as_deref();
        if self.highlighter.is_builtin() && !lang.is_some_and(crate::syntax::known) {
            return Some(crate::syntax::ThemedSpans::Color(std::rc::Rc::from([])));
        }
        let prefix = code.get(..src.coloured)?;
        if prefix.is_empty() {
            return Some(crate::syntax::ThemedSpans::Color(std::rc::Rc::from([])));
        }
        Some(if self.streaming && src.open {
            self.highlighter.themed_spans_streaming(lang, prefix, &self.s.syntax, 0, verified)
        } else {
            self.highlighter.shared_themed_spans(lang, prefix, &self.s.syntax, 0)
        })
    }

    /// Compact 24-byte paint-only [`ColorSpan`](rune::ColorSpan)s for `code` when none of its
    /// highlighted tokens configure a font weight in `self.s.syntax`.
    #[cfg(all(test, feature = "syntax"))]
    pub(in crate::markdown) fn color_syntax_spans(
        &self,
        code: &str,
        source: Option<&Source>,
    ) -> Option<std::rc::Rc<[rune::ColorSpan]>> {
        match self.themed_syntax_spans(code, source, None)? {
            crate::syntax::ThemedSpans::Color(spans) => Some(spans),
            crate::syntax::ThemedSpans::Full(_) => None,
        }
    }

    /// Syntax [`CertifiedSpans`](rune::text::CertifiedSpans) for `code`, classifying actual
    /// emitted token spans under `self.s.syntax` (including any theme weights) and reusing the
    /// streaming highlighter's settled frontier while an open fence grows.
    #[cfg(test)]
    pub(in crate::markdown) fn certified_syntax_spans(
        &self,
        code: &str,
        source: Option<&Source>,
    ) -> rune::text::CertifiedSpans {
        self.certified_syntax_spans_with(code, source, None)
    }

    fn certified_syntax_spans_with(
        &self,
        code: &str,
        source: Option<&Source>,
        verified: Option<crate::syntax::VerifiedSyntaxStream>,
    ) -> rune::text::CertifiedSpans {
        let Some(src) = source.filter(|_| self.s.highlight) else {
            return rune::text::CertifiedSpans::new();
        };
        let lang = src.lang.as_deref();
        // The built-in highlighter leaves other languages plain (and all languages plain without
        // the `syntax` feature); skip the cache for those.
        #[cfg(feature = "syntax")]
        if self.highlighter.is_builtin() && !lang.is_some_and(crate::syntax::known) {
            return rune::text::CertifiedSpans::new();
        }
        #[cfg(not(feature = "syntax"))]
        if self.highlighter.is_builtin() {
            return rune::text::CertifiedSpans::new();
        }
        let Some(prefix) = code.get(..src.coloured) else {
            return rune::text::CertifiedSpans::new();
        };
        if prefix.is_empty() {
            return rune::text::CertifiedSpans::new();
        }
        if self.streaming && src.open {
            self.highlighter
                .certified_spans_streaming_verified(lang, prefix, &self.s.syntax, 0, verified)
        } else {
            self.highlighter
                .certified_spans(lang, prefix, &self.s.syntax, 0)
        }
    }

    #[cfg(test)]
    pub(in crate::markdown) fn syntax_spans(&self, code: &str, source: Option<&Source>) -> Vec<Span> {
        self.certified_syntax_spans(code, source).into_vec()
    }

    /// One row per line, so added and removed lines are tinted opaquely edge to edge and text
    /// colours meet the style's active contrast floor against the painted row fill.
    pub(in crate::markdown) fn diff(&self, src: &str, open: bool, map: Option<&SpanMap>) -> El {
        let s = &self.s;
        let all_hl = self.text_highlights_for(src, map);
        let base_fill = Color { a: 1.0, ..s.code_block_fill };
        let row_style = |tint: Option<Color>, fg: Color| {
            let row_fill = tint.map(|t| crate::tokens::legible::opaque_over(t, base_fill));
            let color = crate::legible(fg, row_fill.unwrap_or(base_fill), s.text_floor);
            (row_fill, color)
        };
        let hunk_style = row_style(None, s.diff_hunk);
        let add_style = row_style(Some(s.diff_add), s.diff_add_text);
        let remove_style = row_style(Some(s.diff_remove), s.diff_remove_text);
        let context_style = row_style(None, s.text);
        let mut c = col().role("code").dir(rune::Direction::Ltr).w_full().py(s.code_block_pad[1]).radius(s.code_block_radius).fill(s.code_block_fill).border(0.5, s.code_block_border).border_layout();
        if self.streaming_motion {
            c = c.growth_card(s.code_block_pad[1], s.code_block_pad[1] * 2.0);
        }
        let mut line_start = 0usize;
        let last = src.bytes().filter(|&b| b == b'\n').count();
        let memo_base =
            (self.allow_inner_memo && open && all_hl.is_empty() && last >= DIFF_LINE_MEMO_MIN).then(|| self.base_hash());
        for (n, raw_line) in src.split('\n').enumerate() {
            let raw_len = raw_line.len();
            let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
            let line_hl = if all_hl.is_empty() || line.is_empty() {
                Vec::new()
            } else {
                let line_end = line_start + line.len();
                all_hl
                    .iter()
                    .filter_map(|h| {
                        let r = h.range();
                        let a = r.start.max(line_start);
                        let b = r.end.min(line_end);
                        (a < b).then(|| h.clone().with_range((a - line_start)..(b - line_start)))
                    })
                    .collect()
            };
            line_start += raw_len + 1;
            let build_row = |line_hl: Vec<TextHighlight>| {
                note_diff_line_build();
                let header = ["@@", "diff ", "index ", "--- ", "+++ "].iter().any(|p| line.starts_with(p));
                let (row_fill, color) = match line.as_bytes().first() {
                    _ if header => hunk_style,
                    Some(b'+') => add_style,
                    Some(b'-') => remove_style,
                    _ => context_style,
                };
                let shown = if line.is_empty() { " " } else { line };
                let mut line_text = tabbed(self, shown, rune::text::CertifiedSpans::new(), line_hl, s.code_block).font(s.code_block).color(color).wrap().wrap_greedy().word_break(self.word_break);
                if self.wrap_anywhere {
                    line_text = line_text.wrap_anywhere();
                }
                let mut r = row()
                    .key(diff_line_key(n))
                    .w_full()
                    .px(s.code_block_pad[0])
                    .child(self.select(self.with_reveal(line_text).w_full()
                        .copy_breaks(if n == 0 { 2 } else { 1 }, if n == last { 2 } else { 1 })));
                if let Some(t) = row_fill {
                    r = r.fill(t);
                }
                r
            };
            let r = if let Some(base) = memo_base.filter(|_| n < last) {
                let digest = rune::memo::digest(&(DIFF_LINE_MEMO_TAG, base, n, line));
                rune::memo::cached(digest, || build_row(line_hl))
            } else {
                build_row(line_hl)
            };
            c = c.child(r);
        }
        c
    }

    /// A diagram, drawn from its complete lines while its fence is still open; until any read
    /// (or for a type it doesn't draw), its source as a code block. While [`Renderer::streaming`],
    /// a fence whose header may yet draw shows nothing until it does, so the source never
    /// flashes before the diagram.
    ///
    /// Only a live open fence is drawn from complete lines: a closed fence, or an open one whose
    /// stream ended, is final and draws all its bytes, last unfinished line included.
    pub(in crate::markdown) fn mermaid(
        &self,
        src: &str,
        source: Option<&Source>,
        map: Option<&SpanMap>,
        index: usize,
        avail_width: Option<f32>,
    ) -> El {
        let open = source.is_some_and(|s| s.open);
        let live = self.streaming && open;
        let lines = if live { source.and_then(|s| src.get(..s.coloured)).unwrap_or(src) } else { src };
        let ctx = FenceContext {
            language: "mermaid",
            style: self.s,
            ink: self.flow.get().ink.unwrap_or(self.s.text),
            available_width: avail_width,
            streaming: self.streaming,
            streaming_motion: self.has_streaming_motion(),
            open,
            scroll_wide: self.scroll_wide,
            index,
        };
        let rendered = if let Some(res) = self.renderers.as_ref().and_then(|r| r.render_diagram(lines, &ctx)) {
            Some((false, res))
        } else if let Some(global_fn) = renderers::global_diagram_renderer() {
            Some((false, global_fn(lines, &ctx)))
        } else {
            #[cfg(feature = "mermaid")]
            {
                let fence = self.fence_doc.filter(|_| !(cfg!(debug_assertions) && rune::memo::is_verifying())).map(|document| rune_mermaid::FenceId {
                    document,
                    index,
                    offset: map.and_then(|m| m.0.first()).map_or(0, |entry| entry.src_start as usize),
                });
                Some((
                    true,
                    crate::mermaid::diagram(
                        lines,
                        self.s,
                        crate::mermaid::FenceState { streaming: self.streaming, open },
                        fence,
                    ),
                ))
            }
            #[cfg(not(feature = "mermaid"))]
            {
                None
            }
        };
        // The card sits in a bare holder, so a fence that draws nothing yet holds its place
        // and the card mounts into it (fading in) rather than the block turning into one.
        let holder = || col().dir(rune::Direction::Ltr).w_full().transition(rune::Transition::none());
        match rendered {
            Some((_, Some(d))) => {
                // Motion off: every change lands at once, and so does every node, edge and frame
                // the drawing gains (its own transition would otherwise draw or grow them in).
                let card = if self.streaming_motion { d } else { d.instant_changes().instant_entrances() }.key("card");
                let card = match &self.diagram_frame {
                    Some(f) => f(card, &DiagramFrame { index, source: lines, open }),
                    None => card,
                };
                holder().child(card)
            }
            Some((_builtin, None)) => {
                #[cfg(feature = "mermaid")]
                if _builtin && live && crate::mermaid::may_draw(lines) {
                    return holder();
                }
                // Mermaid source fallback stays unwrapped; wrapping applies to regular code blocks.
                col().w_full().child(self.code(src, source, map, false).key("source"))
            }
            None => {
                if let Some(placeholder) = self
                    .renderers
                    .as_ref()
                    .and_then(|r| r.render_diagram_placeholder(lines, &ctx))
                    .or_else(|| renderers::global_diagram_placeholder().and_then(|f| f(lines, &ctx)))
                {
                    return holder().child(placeholder.key("placeholder"));
                }
                // Mermaid source fallback stays unwrapped; wrapping applies to regular code blocks.
                self.code(src, source, map, false)
            }
        }
    }

    pub(super) fn deep_tail(&self, inl: &Inline, lines: usize, map: &SpanMap) -> El {
        const CHUNK_CAP: usize = 32 * 1024;
        let s = &self.s;
        let flow = self.flow.get();
        let pad = " ".repeat(flow.cols);
        let label = rune::labels::label(rune::Label::MoreNestedLines(lines));
        let header = el()
            .key("more")
            .role("note")
            .label(label.clone())
            .w_full()
            .child(self.with_reveal(text(label)).font(s.code_block).color(s.muted).w_full().a11y_hidden());
        let all_hl = self.text_highlights_for(&inl.text, Some(map));
        let ink = flow.ink.unwrap_or(s.text);
        let mut card = col()
            .key("deep-tail")
            .w_full()
            .gap(4.0)
            .px(10.0)
            .py(8.0)
            .radius(s.code_block_radius)
            .fill(s.code_block_fill)
            .border(0.5, s.code_block_border)
            .border_layout()
            .child(header);

        let full = inl.text.as_str();
        let mut start = 0usize;
        let mut chunk_idx = 0usize;
        while start < full.len() || chunk_idx == 0 {
            let max_end = (start + CHUNK_CAP).min(full.len());
            let end = if max_end == full.len() {
                full.len()
            } else if let Some(rel_nl) = full.as_bytes()[start..max_end].iter().rposition(|&b| b == b'\n') {
                start + rel_nl
            } else {
                let mut boundary = max_end;
                while boundary > start && !full.is_char_boundary(boundary) {
                    boundary -= 1;
                }
                if boundary > start {
                    boundary
                } else {
                    let mut fwd = max_end + 1;
                    while fwd < full.len() && !full.is_char_boundary(fwd) {
                        fwd += 1;
                    }
                    fwd
                }
            };
            let slice = &full[start..end];
            let chunk_hl: Vec<TextHighlight> = all_hl
                .iter()
                .filter_map(|h| {
                    let r = h.range();
                    let a = r.start.max(start);
                    let b = r.end.min(end);
                    (a < b).then(|| h.clone().with_range((a - start)..(b - start)))
                })
                .collect();
            let is_last = end >= full.len();
            let mut chunk_text = tabbed(self, slice, rune::text::CertifiedSpans::new(), chunk_hl, s.code_block).font(s.code_block).color(ink).wrap().wrap_greedy().word_break(self.word_break);
            if self.wrap_anywhere {
                chunk_text = chunk_text.wrap_anywhere();
            }
            let node = self
                .select(
                    self.with_reveal(chunk_text)
                        .w_full()
                        .copy_prefix(pad.clone())
                        .copy_breaks(if chunk_idx == 0 { 2 } else { 1 }, if is_last { 2 } else { 1 }),
                )
                .key(format!("c{chunk_idx}"));
            card = card.child(node);
            chunk_idx += 1;
            if is_last {
                break;
            }
            start = if full.as_bytes().get(end) == Some(&b'\n') { end + 1 } else { end };
        }
        card
    }
}

#[cfg(all(test, feature = "syntax"))]
#[path = "code/stream_syntax_tests.rs"]
mod stream_syntax_tests;

#[cfg(test)]
#[path = "code_tests.rs"]
mod tests;
