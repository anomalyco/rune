//! Monospace and fenced blocks: code blocks, syntax spans, diff fences, Mermaid diagrams, and
//! deeply nested plain tails.

use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasherDefault, Hash};

use super::super::*;
use super::{Renderer, hash_of};

type AsciiMetrics = Option<([f32; 95], f32, bool)>;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct OverflowKey {
    digest: (u64, u64),
    len: usize,
    font: u64,
    avail: u32,
    epoch: u64,
}

#[derive(Default)]
struct OverflowCache {
    map: HashMap<OverflowKey, bool, BuildHasherDefault<rune_motion::Fx>>,
    order: VecDeque<OverflowKey>,
}

impl OverflowCache {
    const CAP: usize = 256;
    fn get(&self, key: &OverflowKey) -> Option<bool> {
        self.map.get(key).copied()
    }
    fn insert(&mut self, key: OverflowKey, value: bool) {
        if self.map.insert(key, value).is_none() {
            self.order.push_back(key);
            while self.order.len() > Self::CAP {
                if let Some(old) = self.order.pop_front() {
                    self.map.remove(&old);
                }
            }
        }
    }
}

#[derive(Default)]
struct CodeMetricCaches {
    ascii: HashMap<u64, AsciiMetrics, BuildHasherDefault<rune_motion::Fx>>,
    overflow: OverflowCache,
}

fn rest_code_caches(c: &mut CodeMetricCaches, _commit_gen: u64) {
    c.ascii.clear();
    if c.ascii.capacity() > 32 { c.ascii.shrink_to(0); }
    c.overflow.map.clear();
    c.overflow.order.clear();
    if c.overflow.map.capacity() > 32 { c.overflow.map.shrink_to(0); }
    if c.overflow.order.capacity() > 32 { c.overflow.order.shrink_to(0); }
}

fn code_caches_slot() -> Rc<RefCell<CodeMetricCaches>> {
    rune::runtime_slot(CodeMetricCaches::default, Some(rest_code_caches))
}

/// Cached printable-ASCII advances, widest advance, and `fixed_pitch` for `(font, font_epoch)`,
/// scoped per runtime and sourced from `TextSystem::ascii_line` (no global mutex on hit).
fn ascii_metrics_cached(font: TextStyle, epoch: u64) -> AsciiMetrics {
    let key = hash_of((font, epoch));
    let slot = code_caches_slot();
    let cached = slot.borrow().ascii.get(&key).copied();
    if let Some(m) = cached {
        return m;
    }
    let m = rune::text::ascii_metrics(font);
    let mut guard = slot.borrow_mut();
    if guard.ascii.len() >= 64 {
        guard.ascii.clear();
    }
    guard.ascii.insert(key, m);
    m
}

/// Whether every byte of `s` is printable ASCII (`0x20..0x7f`), eight bytes at a time.
fn is_printable_ascii(s: &[u8]) -> bool {
    let (chunks, rem) = s.as_chunks::<8>();
    for &c in chunks {
        let w = u64::from_le_bytes(c);
        let low = w.wrapping_sub(0x2020_2020_2020_2020) & !w;
        let high = w.wrapping_add(0x0101_0101_0101_0101) | w;
        if (low | high) & 0x8080_8080_8080_8080 != 0 {
            return false;
        }
    }
    rem.iter().all(|b| (0x20..0x7f).contains(b))
}

fn is_printable_ascii_or_tab(s: &[u8]) -> bool {
    s.iter().all(|&b| (0x20..0x7f).contains(&b) || b == b'\t')
}

/// Measures one logical code line in points, matching `Renderer::code` (`mono_tab_stops` for
/// monospace families, `tabbed()`'s 4-column padding for non-monospace).
fn measure_code_line(line: &str, font: TextStyle, mono_family: bool) -> f32 {
    if mono_family || !line.contains('\t') {
        return rune::text::measure(line, &[], font, None).0;
    }
    let mut shown = String::with_capacity(line.len() + 16);
    let mut col = 0usize;
    for ch in line.chars() {
        if ch == '\t' {
            let pad = 3 - (col % 4);
            shown.push('\t');
            shown.extend(std::iter::repeat_n(' ', pad));
            col += pad + 1;
        } else {
            shown.push(ch);
            col += 1;
        }
    }
    rune::text::measure(&shown, &[], font, None).0
}

fn line_overflows(
    line: &str,
    font: TextStyle,
    avail: f32,
    ascii: Option<&([f32; 95], f32, bool)>,
    mono_family: bool,
    non_ascii_ub: f32,
) -> bool {
    let bytes = line.as_bytes();
    let has_tab = bytes.contains(&b'\t');
    if let Some(&(ref advance, widest, fixed_pitch)) = ascii {
        if !has_tab && is_printable_ascii(bytes) {
            if fixed_pitch {
                let col_w = advance[0];
                if col_w > 0.0 {
                    let est = bytes.len() as f32 * col_w;
                    if est > avail + col_w {
                        return true;
                    }
                    if est + col_w < avail {
                        return false;
                    }
                }
                return measure_code_line(line, font, mono_family) > avail;
            }
            if bytes.len() as f32 * widest * 1.05 + 2.0 <= avail {
                return false;
            }
            let sum: f32 = bytes.iter().map(|&b| advance[(b - 0x20) as usize]).sum();
            if sum * 1.05 + 2.0 <= avail {
                return false;
            }
            return measure_code_line(line, font, mono_family) > avail;
        }
        if fixed_pitch && mono_family && font.tracking == 0.0 && is_printable_ascii_or_tab(bytes) {
            let col_w = advance[0];
            if col_w > 0.0 {
                let mut cols = 0usize;
                for &b in bytes {
                    if b == b'\t' {
                        cols += 4 - (cols % 4);
                    } else {
                        cols += 1;
                    }
                }
                let est = cols as f32 * col_w;
                if est > avail + col_w {
                    return true;
                }
                if est + col_w < avail {
                    return false;
                }
            }
            return measure_code_line(line, font, mono_family) > avail;
        }
        if !has_tab {
            let mut ub = 0.0f32;
            for ch in line.chars() {
                let u = ch as u32;
                if (0x20..0x7f).contains(&u) {
                    ub += advance[(u - 0x20) as usize];
                } else {
                    ub += non_ascii_ub;
                }
            }
            if ub * 1.05 + 2.0 <= avail {
                return false;
            }
        }
    }
    measure_code_line(line, font, mono_family) > avail
}

/// Lazily checks whether any unwrapped line of `code` exceeds the code card's inner width at
/// device `scale`, matching `border_layout()`'s pixel-snapped 0.5 pt border (`device::border`).
pub(in crate::markdown) fn code_overflows_at(
    code: &str,
    digest: Option<(u64, u64)>,
    font: TextStyle,
    text_width: Option<f32>,
    inset: f32,
    pad_x: f32,
    scale: f32,
) -> bool {
    let Some(text_w) = text_width else { return false };
    if code.is_empty() {
        return false;
    }
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    // Match `rune::runtime::commit::device::border` + `pixel_snap::line_width` for `.border(0.5, ..)`.
    let border_side = (0.5 * s + 1.0 / 64.0).floor().max(1.0) / s;
    let avail = text_w - inset - 2.0 * pad_x - 2.0 * border_side;
    if avail <= 0.0 {
        return code.bytes().any(|b| b != b'\n' && b != b'\r');
    }
    let epoch = rune::text::font_epoch();
    let digest = digest.unwrap_or_else(|| {
        let mut h = memo::PairHasher::new();
        code.hash(&mut h);
        h.finish128()
    });
    let key = OverflowKey { digest, len: code.len(), font: hash_of(font), avail: avail.to_bits(), epoch };
    let caches = code_caches_slot();
    let cached = caches.borrow().overflow.get(&key);
    if let Some(hit) = cached {
        return hit;
    }
    let ascii = ascii_metrics_cached(font, epoch);
    let mono_family = matches!(font.family, Family::Mono | Family::SystemMono);
    let non_ascii_ub = ascii.map_or(font.size, |(_, widest, _)| widest.max(font.size)) * 2.5;
    let mut overflows = false;
    'lines: for raw in code.split('\n') {
        let trimmed = raw.strip_suffix('\r').unwrap_or(raw);
        for line in trimmed.split('\r') {
            if !line.is_empty() && line_overflows(line, font, avail, ascii.as_ref(), mono_family, non_ascii_ub) {
                overflows = true;
                break 'lines;
            }
        }
    }
    caches.borrow_mut().overflow.insert(key, overflows);
    overflows
}

/// Shell languages, which [`MarkdownStyle::shell_code`] styles apart (`markdown.tsx`'s list).
const SHELLS: [&str; 7] = ["bash", "sh", "shell", "zsh", "fish", "console", "terminal"];
/// Plain-text fence names, which [`MarkdownStyle::plain_code_text`] colours as a fence with none.
const PLAIN_TEXT: [&str; 4] = ["text", "txt", "plain", "plaintext"];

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
    if !code.contains('\t') || matches!(style.family, Family::Mono | Family::SystemMono) {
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
    code: &str,
    spans: rune::text::CertifiedSpans,
    highlights: Vec<TextHighlight>,
    style: TextStyle,
) -> El {
    let (shown, spans, highlights, uncopied) = prepare_code_spans(code, spans, highlights, style);
    uncopied.into_iter().fold(
        rich(shown, spans.into_vec()).text_highlights(highlights),
        |el, (start, end)| el.uncopied(start..end),
    )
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
        let s = &self.s;
        let highlights = self.text_highlights_for(code, map);
        let shell = s.shell.filter(|_| source.and_then(|src| src.lang.as_deref()).is_some_and(|l| SHELLS.iter().any(|sh| l.eq_ignore_ascii_case(sh))));
        let plain = source.and_then(|src| src.lang.as_deref()).is_none_or(|l| PLAIN_TEXT.iter().any(|p| l.eq_ignore_ascii_case(p)));
        let (fill, border, ink) = match shell {
            Some(sh) => (sh.fill, sh.border, sh.text),
            None if plain => (s.code_block_fill, s.code_block_border, s.plain_code_text.or(s.code_text).unwrap_or(s.text)),
            None => (s.code_block_fill, s.code_block_border, s.code_text.unwrap_or(s.text)),
        };
        let needs_tab_pad = code.contains('\t') && !matches!(s.code_block.family, Family::Mono | Family::SystemMono);
        let body = if shell.is_none() && !needs_tab_pad && let Some(shared) = self.shared_syntax_spans(code, source) {
            match shared {
                rune::SharedSpans::Empty => rich(code, Vec::new()),
                rune::SharedSpans::Shared(rc) => El::rich_shared(code, rc),
                other => rich(code, other.into_vec()),
            }
            .text_highlights(highlights)
        } else {
            let spans = if shell.is_some() {
                rune::text::CertifiedSpans::new()
            } else {
                self.certified_syntax_spans(code, source)
            };
            tabbed(code, spans, highlights, s.code_block)
        }
        .font(s.code_block)
        .color(ink)
        .by_line();
        // Under `scroll_wide`, unwrapped code sits inside `scroll_x()` with unconstrained width
        // (`max_width = None`), so `wrap_anywhere().wrap_greedy()` has zero effect while unwrapped
        // and keeps `shape_key`/`style_key` identical across wrap toggles so already-shaped lines
        // rebreak in place without reshaping.
        let body = if wrapped || self.scroll_wide {
            body.wrap_anywhere().wrap_greedy()
        } else if self.wrap_anywhere {
            body.wrap_anywhere()
        } else {
            body
        };
        let body = self.with_reveal(body).copy_breaks(2, 2);
        // `.highlights`' `border: 0.5px` takes its device pixel each side, inside which the padding sits.
        // Code reads left to right in any document, as `markdown.css` isolates it.
        let frame = col().role("code").dir(rune::Direction::Ltr).w_full().radius(s.code_block_radius).fill(fill).border(0.5, border).border_layout();
        let frame = if self.has_streaming_motion() { frame.clip_rounded(s.code_block_radius).growth_card(0.0, 36.0) } else { frame };
        if self.scroll_wide {
            // Keep `frame -> scroll -> pad -> body` in both states so toggling wrap keeps `body`'s
            // `NodeId` (preventing word-reveal replay and selection loss), while leaving the
            // unwrapped tree identical to `scroll_wide(true)` without wrapping.
            let viewport = if wrapped {
                col().key("scroll").w_full()
            } else {
                let v = col().key("scroll").w_full().scroll_x();
                if s.wide_fade > 0.0 { v.scroll_edge_fade(s.wide_fade) } else { v }
            };
            let inner = col().px(s.code_block_pad[0]).py(s.code_block_pad[1]);
            let inner = if wrapped {
                inner.w_full().child(self.select(body.w_full()))
            } else {
                inner.child(self.select(body))
            };
            return frame.child(viewport.child(inner));
        }
        frame.px(s.code_block_pad[0]).py(s.code_block_pad[1]).child(self.select(body.w_full()))
    }

    /// Cached shared spans for settled code fences (returns `None` while an open streaming fence
    /// is still growing so streaming fences keep reusing the incremental lexer frontier).
    fn shared_syntax_spans(&self, code: &str, source: Option<&Source>) -> Option<rune::SharedSpans> {
        let src = source.filter(|_| self.s.highlight)?;
        if self.streaming && src.open {
            return None;
        }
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
        Some(rune::SharedSpans::from_shared(
            self.highlighter.shared_spans(lang, prefix, &self.s.syntax, 0),
        ))
    }

    /// Syntax [`CertifiedSpans`](rune::text::CertifiedSpans) for `code`, classifying actual
    /// emitted token spans under `self.s.syntax` (including any theme weights) and reusing the
    /// streaming highlighter's settled frontier while an open fence grows.
    pub(in crate::markdown) fn certified_syntax_spans(
        &self,
        code: &str,
        source: Option<&Source>,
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
                .certified_spans_streaming(lang, prefix, &self.s.syntax, 0)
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
    pub(in crate::markdown) fn diff(&self, src: &str, map: Option<&SpanMap>) -> El {
        let s = &self.s;
        let all_hl = self.text_highlights_for(src, map);
        let base_fill = Color { a: 1.0, ..s.code_block_fill };
        let mut c = col().role("code").dir(rune::Direction::Ltr).w_full().py(s.code_block_pad[1]).radius(s.code_block_radius).fill(s.code_block_fill).border(0.5, s.code_block_border).border_layout();
        if self.streaming_motion {
            c = c.growth_card(s.code_block_pad[1], s.code_block_pad[1] * 2.0);
        }
        let mut line_start = 0usize;
        let last = src.split('\n').count() - 1;
        for (n, line) in src.split('\n').enumerate() {
            let line_end = line_start + line.len();
            let line_hl: Vec<TextHighlight> = all_hl
                .iter()
                .filter_map(|h| {
                    let r = h.range();
                    let a = r.start.max(line_start);
                    let b = r.end.min(line_end);
                    (a < b).then(|| h.clone().with_range((a - line_start)..(b - line_start)))
                })
                .collect();
            line_start = line_end + 1;
            let line = line.strip_suffix('\r').unwrap_or(line);
            let header = ["@@", "diff ", "index ", "--- ", "+++ "].iter().any(|p| line.starts_with(p));
            let (tint, color) = match line.as_bytes().first() {
                _ if header => (None, s.diff_hunk),
                Some(b'+') => (Some(s.diff_add), s.diff_add_text),
                Some(b'-') => (Some(s.diff_remove), s.diff_remove_text),
                _ => (None, s.text),
            };
            let row_fill = tint.map(|t| crate::tokens::legible::opaque_over(t, base_fill));
            let color = crate::legible(color, row_fill.unwrap_or(base_fill), s.text_floor);
            let shown = if line.is_empty() { " " } else { line };
            let mut line_text = tabbed(shown, rune::text::CertifiedSpans::new(), line_hl, s.code_block).font(s.code_block).color(color).wrap().wrap_greedy();
            if self.wrap_anywhere {
                line_text = line_text.wrap_anywhere();
            }
            let mut r = row()
                .key(format!("l{n}"))
                .w_full()
                .px(s.code_block_pad[0])
                .child(self.select(self.with_reveal(line_text).w_full()
                    .copy_breaks(if n == 0 { 2 } else { 1 }, if n == last { 2 } else { 1 })));
            if let Some(t) = row_fill {
                r = r.fill(t);
            }
            c = c.child(r);
        }
        c
    }

    /// A diagram, drawn from its complete lines while its fence is still open; until any read
    /// (or for a type it doesn't draw), its source as a code block. While [`Renderer::streaming`],
    /// a fence whose header may yet draw shows nothing until it does, so the source never
    /// flashes before the diagram.
    pub(in crate::markdown) fn mermaid(&self, src: &str, source: Option<&Source>, map: Option<&SpanMap>, index: usize) -> El {
        #[cfg(not(feature = "mermaid"))]
        let _ = index;
        #[cfg(feature = "mermaid")]
        {
            let open = source.is_some_and(|s| s.open);
            let lines = if open { &src[..source.map_or(src.len(), |s| s.coloured.min(src.len()))] } else { src };
            // The card sits in a bare holder, so a fence that draws nothing yet holds its place
            // and the card mounts into it (fading in) rather than the block turning into one.
            let holder = || col().w_full().transition(rune::Transition::none());
            if let Some(d) = crate::mermaid::diagram(lines, &self.s.diagram, self.has_streaming_motion(), open) {
                let card = if self.streaming_motion { d } else { d.instant_changes() }.key("card");
                let card = match &self.diagram_frame {
                    Some(f) => f(card, &DiagramFrame { index, source: lines, open }),
                    None => card,
                };
                return holder().child(card);
            }
            if open && self.streaming && crate::mermaid::may_draw(lines) {
                return holder();
            }
            // Mermaid source fallback stays unwrapped; wrapping applies to regular code blocks.
            col().w_full().child(self.code(src, source, map, false).key("source"))
        }
        #[cfg(not(feature = "mermaid"))]
        // Mermaid source fallback stays unwrapped; wrapping applies to regular code blocks.
        self.code(src, source, map, false)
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
            let mut chunk_text = tabbed(slice, rune::text::CertifiedSpans::new(), chunk_hl, s.code_block).font(s.code_block).color(ink).wrap().wrap_greedy();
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

#[cfg(test)]
mod tests {
    use std::hash::{BuildHasher, RandomState};

    use rune::color::hex;
    use rune::{Cx, El, Env, Runtime, col};

    use crate::tokens::palette::contrast;
    use crate::{Kit, Markdown, MarkdownStyle};

    const SAMPLE_DIFF: &str = "```diff\n@@ -1,2 +1,2 @@\n context line\n-let old_val = 1; // comment\n+let new_val = 2; // comment\n```\n";

    #[test]
    fn markdown_diff_fences_hold_every_row_to_contrast_floor_across_modes() {
        struct App {
            style: MarkdownStyle,
        }
        fn view(s: &App, _: &mut Cx<App>) -> El {
            col().w_full().child(Markdown::new(SAMPLE_DIFF).render(&s.style))
        }

        let low_add = hex("#76c893").unwrap();
        let low_del = hex("#e5989b").unwrap();
        let low_hunk = hex("#8e8e93").unwrap();

        for dark in [false, true] {
            for hc in [false, true] {
                let base_kit = Kit::neutral(dark);
                let k = if hc { base_kit.increased_contrast() } else { base_kit };
                let floor = k.text_floor();
                let variants = [
                    ("default", MarkdownStyle::from_kit(&k)),
                    ("tinted-0.5", MarkdownStyle::from_kit(&k).diff_text_tint(0.5)),
                    ("tinted-1.0", MarkdownStyle::from_kit(&k).diff_text_tint(1.0)),
                    (
                        "custom-low-contrast",
                        MarkdownStyle::from_kit(&k)
                            .diff_text(low_add, low_del)
                            .diff_hunk(low_hunk),
                    ),
                    (
                        "translucent-rows",
                        MarkdownStyle::from_kit(&k)
                            .diff(hex("#22c55e").unwrap().alpha(0.25), hex("#ef4444").unwrap().alpha(0.25))
                            .diff_text_tint(0.75),
                    ),
                ];

                for (variant, style) in variants {
                    let mut rt = Runtime::new(App { style }, view, (520.0, 260.0), Env::new(dark, 1.0));
                    rt.set_srgb_blend(false);
                    rt.frame(0.0);

                    let els = rt.elements();
                    let block_fill = els.iter().find(|e| e.key.as_deref() == Some("b0")).expect("diff card").fill;
                    assert_eq!(block_fill.a, 1.0, "dark={dark} hc={hc} {variant}: card fill opaque");

                    let row_fill = |key: &str| {
                        let f = els.iter().find(|e| e.key.as_deref() == Some(key)).expect(key).fill;
                        if f.a > 0.0 { f } else { block_fill }
                    };
                    let text_color = |needle: &str| {
                        els.iter()
                            .find(|e| e.text.as_deref() == Some(needle))
                            .unwrap_or_else(|| panic!("missing line {needle:?}"))
                            .text_color
                            .expect("line text_color")
                    };

                    let add_fill = row_fill("l3");
                    let del_fill = row_fill("l2");
                    assert_eq!(add_fill.a, 1.0, "dark={dark} hc={hc} {variant}: add row must be opaque");
                    assert_eq!(del_fill.a, 1.0, "dark={dark} hc={hc} {variant}: del row must be opaque");

                    for (line_label, needle, bg) in [
                        ("hunk", "@@ -1,2 +1,2 @@", block_fill),
                        ("context", " context line", block_fill),
                        ("removed", "-let old_val = 1; // comment", del_fill),
                        ("added", "+let new_val = 2; // comment", add_fill),
                    ] {
                        let fg = text_color(needle);
                        assert_eq!(fg.a, 1.0, "dark={dark} hc={hc} {variant} {line_label}: fg opaque");
                        let ratio = contrast(fg, bg);
                        assert!(
                            ratio >= floor,
                            "dark={dark} hc={hc} {variant} {line_label}: contrast {ratio} < {floor}",
                        );
                    }
                }
            }
        }

        // Toggling increased_contrast updates MarkdownStyle hash even when diff fills are overridden.
        let hasher = RandomState::new();
        let add = hex("#103020").unwrap();
        let del = hex("#301018").unwrap();
        let s_norm = MarkdownStyle::from_kit(&Kit::neutral(true)).diff(add, del);
        let s_hc = MarkdownStyle::from_kit(&Kit::neutral(true).increased_contrast()).diff(add, del);
        assert_ne!(hasher.hash_one(&s_norm), hasher.hash_one(&s_hc));
    }

    #[test]
    fn prepare_code_spans_preserves_proof_on_mono_tabs_and_invalidates_on_proportional_tab_shift() {
        let c1 = hex("#c792ea").unwrap();
        let c2 = hex("#82aaff").unwrap();
        let code = "a\tbc\nxy";
        let make_spans = || -> rune::text::CertifiedSpans {
            [rune::Span::new(0, 1).color(c1), rune::Span::new(2, 4).color(c2)]
                .into_iter()
                .collect()
        };

        // Monospace style keeps raw `\t` bytes and preserves `paint_only && sorted_disjoint`.
        let mono = rune::TextStyle::new(13.0, 400.0).mono();
        let (shown_mono, spans_mono, _, uncopied_mono) =
            super::prepare_code_spans(code, make_spans(), Vec::new(), mono);
        assert_eq!(shown_mono.as_ref(), code);
        assert!(uncopied_mono.is_empty());
        assert!(spans_mono.is_paint_only_and_disjoint());

        // Proportional style without tabs also preserves the proof.
        let prop = rune::TextStyle::new(13.0, 400.0);
        let (_, spans_no_tab, _, _) =
            super::prepare_code_spans("a bc\nxy", make_spans(), Vec::new(), prop);
        assert!(spans_no_tab.is_paint_only_and_disjoint());

        // Proportional style with tabs pads to 4-column stops, shifts spans, and invalidates proof.
        let (shown_prop, spans_prop, _, uncopied_prop) =
            super::prepare_code_spans(code, make_spans(), Vec::new(), prop);
        assert_eq!(shown_prop.as_ref(), "a\t  bc\nxy");
        assert_eq!(uncopied_prop, vec![(2, 4)]);
        assert_eq!(spans_prop.proof(), rune::text::SpanProof::UNCERTIFIED);
        assert_eq!((spans_prop[0].start, spans_prop[0].end), (0, 1));
        assert_eq!((spans_prop[1].start, spans_prop[1].end), (4, 6));
    }

    #[cfg(feature = "syntax")]
    #[test]
    fn certified_syntax_spans_handles_weighted_heading_theme_and_reuses_streaming_frontier() {
        use std::rc::Rc;

        use crate::markdown::parser::parse_doc;
        use crate::markdown::render::test_renderer;
        use crate::syntax::{Syntax, SyntaxTheme};

        let weighted = SyntaxTheme::neutral(true).with_weight(Syntax::Heading, 700.0);
        let style = MarkdownStyle::neutral(true).syntax_theme(weighted);

        // Closed Rust fence emits zero Heading tokens, staying paint-only and disjoint even under
        // a theme that bolds `Syntax::Heading`.
        let rust_doc = "```rust\nfn add(a: i32, b: i32) -> i32 { a + b }\n```\n";
        let (blocks, sources, tasks, _, _, _) = parse_doc(rust_doc, true);
        let md = Markdown::new(rust_doc);
        let renderer = test_renderer(&md, &style, Rc::new(sources.clone()), Rc::new(tasks));
        let crate::markdown::Block::Code(ref rust_code) = blocks[0] else {
            panic!("expected code block");
        };
        let rust_spans = renderer.certified_syntax_spans(rust_code, Some(&sources[0]));
        assert!(!rust_spans.is_empty());
        assert!(rust_spans.is_paint_only_and_disjoint());

        // Closed Markdown fence with `# Heading` emits a weighted span, clearing `paint_only`.
        let md_fence = "```markdown\n# Heading Title\nbody text\n```\n";
        let (md_blocks, md_sources, md_tasks, _, _, _) = parse_doc(md_fence, true);
        let md_cfg = Markdown::new(md_fence);
        let md_renderer = test_renderer(&md_cfg, &style, Rc::new(md_sources.clone()), Rc::new(md_tasks));
        let crate::markdown::Block::Code(ref inner_md) = md_blocks[0] else {
            panic!("expected markdown code block");
        };
        let heading_spans = md_renderer.certified_syntax_spans(inner_md, Some(&md_sources[0]));
        assert!(!heading_spans.is_empty());
        assert!(!heading_spans.is_paint_only(), "weighted Markdown heading inside fence must clear paint_only");
        assert!(heading_spans.is_sorted_disjoint());

        // Open streaming Rust fence converts 0 spans on mid-line tokens when `coloured` is steady.
        let open_mid_1 = "```rust\nlet first = 1;\nlet sec";
        let (ob1, os1, ot1, _, _, _) = parse_doc(open_mid_1, true);
        let omd1 = Markdown::new(open_mid_1).streaming(true);
        let or1 = test_renderer(&omd1, &style, Rc::new(os1.clone()), Rc::new(ot1));
        let crate::markdown::Block::Code(ref oc1) = ob1[0] else {
            panic!("expected open code block");
        };
        let first_stream = or1.certified_syntax_spans(oc1, Some(&os1[0]));
        assert!(first_stream.is_paint_only_and_disjoint());

        rune::text::reset_span_proof_stats();
        let open_mid_2 = "```rust\nlet first = 1;\nlet second = 2";
        let (ob2, os2, ot2, _, _, _) = parse_doc(open_mid_2, true);
        let omd2 = Markdown::new(open_mid_2).streaming(true);
        let or2 = test_renderer(&omd2, &style, Rc::new(os2.clone()), Rc::new(ot2));
        let crate::markdown::Block::Code(ref oc2) = ob2[0] else {
            panic!("expected open code block");
        };
        let second_stream = or2.certified_syntax_spans(oc2, Some(&os2[0]));
        let mid_stats = rune::text::reset_span_proof_stats();
        assert_eq!(mid_stats.converted, 0, "mid-line streaming token with unchanged settled prefix must convert 0 spans");
        assert_eq!(second_stream, first_stream);
    }
}
