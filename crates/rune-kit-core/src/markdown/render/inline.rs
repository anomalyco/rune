//! Inline text rendering: style spans, inline code padding, highlights, selection, reveal, and
//! paragraphs.

use super::super::*;
use super::{PadStyle, Renderer, hash_of};

/// Inline math's size against the text around it, on top of KaTeX's own 1.21 em: 1.1 em, so
/// its digits and letters stand as tall as the sans text's beside them.
#[cfg(feature = "math")]
const INLINE_MATH_SIZE: f32 = 1.1 / 1.21;

#[derive(Default)]
struct PadStyles(std::collections::HashMap<u64, PadStyle, std::hash::BuildHasherDefault<rune_motion::Fx>>);

fn rest_pad_styles(c: &mut PadStyles, _commit_gen: u64) {
    c.0.clear();
    if c.0.capacity() > 32 { c.0.shrink_to(0); }
}

fn pad_styles_slot() -> Rc<RefCell<PadStyles>> {
    rune::runtime_slot(PadStyles::default, Some(rest_pad_styles))
}

/// Maximum distinct streaming documents retained per runtime (`128 * 16 B = 2 KiB` cap).
const MAX_GREEDY_DOCS: usize = 128;

/// Per-runtime record of the active open streaming paragraph laid out under
/// [`ParaJustify::Greedy`] per explicitly keyed document identity (`doc_id`), so flipping
/// `Markdown::streaming(true) -> streaming(false)` preserves its already-drawn line breaks and
/// height on settle without ever bleeding across unkeyed or unrelated static documents.
#[derive(Default)]
struct GreedyStreamed {
    entries: Vec<(u64, u64)>,
    next: usize,
}

impl GreedyStreamed {
    fn record(&mut self, doc_id: u64, para_key: u64) {
        if let Some(slot) = self.entries.iter_mut().find(|(d, _)| *d == doc_id) {
            slot.1 = para_key;
            return;
        }
        if self.entries.len() < MAX_GREEDY_DOCS {
            self.entries.push((doc_id, para_key));
        } else {
            let idx = self.next % MAX_GREEDY_DOCS;
            self.entries[idx] = (doc_id, para_key);
            self.next = (idx + 1) % MAX_GREEDY_DOCS;
        }
    }

    fn remove_doc(&mut self, doc_id: u64) {
        if let Some(pos) = self.entries.iter().position(|&(d, _)| d == doc_id) {
            self.entries.swap_remove(pos);
            if self.next > self.entries.len() {
                self.next = 0;
            }
        }
    }

    fn has_doc(&self, doc_id: u64) -> bool {
        self.entries.iter().any(|&(d, _)| d == doc_id)
    }

    fn matches(&self, doc_id: u64, para_key: u64) -> bool {
        self.entries.iter().any(|&(d, p)| d == doc_id && p == para_key)
    }
}

fn greedy_streamed_slot() -> Rc<RefCell<GreedyStreamed>> {
    rune::runtime_slot(GreedyStreamed::default, None)
}

/// Computes a stable document identity for streaming-tail settle parity strictly from explicit
/// document identity ([`Markdown::key`], [`StreamSourceKey`], or [`Markdown::block_keys`]),
/// scoped by the active memo/virtual-row scope and never derived from raw paragraph text or
/// positional call order. Returns `None` for unkeyed documents or outside a live `Runtime`
/// view build.
pub(in crate::markdown) fn greedy_doc_id(
    key: Option<&str>,
    stream_key: Option<StreamSourceKey>,
    block_keys: &[(usize, String)],
    dialect: Dialect,
    transform: Option<&InputTransform>,
) -> Option<u64> {
    if rune::current_runtime_id() == 0 {
        return None;
    }
    let (scope, virtual_row) = rune::memo::build_scope()?;
    let tx_id = transform.map(InputTransform::id);
    if let Some(k) = key {
        return Some(hash_of((1u8, k, scope, virtual_row, dialect, tx_id)));
    }
    if let Some(sk) = stream_key {
        return Some(hash_of((2u8, sk.source_id, sk.epoch, dialect, tx_id)));
    }
    if !block_keys.is_empty() {
        return Some(hash_of((3u8, scope, virtual_row, block_keys, dialect, tx_id)));
    }
    None
}

fn greedy_para_key(
    doc_id: u64,
    top_block: usize,
    block_key: &str,
    flow: super::Flow,
    map: Option<&SpanMap>,
    text: &str,
) -> u64 {
    let span = map.and_then(|m| {
        let start = m.0.iter().map(|e| e.src_start).min()?;
        let end = m.0.iter().map(|e| e.src_end).max()?;
        Some((start, end))
    });
    hash_of((doc_id, top_block, block_key, flow.lists, flow.quoted, span, text))
}

/// Whether the active live `Runtime` laid out an open streaming paragraph of document `doc_id`
/// under [`ParaJustify::Greedy`].
pub(in crate::markdown) fn has_streamed_greedy_doc(doc_id: Option<u64>) -> bool {
    let Some(doc_id) = doc_id else {
        return false;
    };
    greedy_streamed_slot().borrow().has_doc(doc_id)
}

/// Clears any recorded open streaming paragraph for document `doc_id` in the active live
/// `Runtime` (for example when a subsequent non-paragraph block closes the streaming tail).
pub(in crate::markdown) fn clear_streamed_greedy_doc(doc_id: Option<u64>) {
    if !(cfg!(debug_assertions) && rune::memo::is_verifying()) && let Some(doc_id) = doc_id {
        greedy_streamed_slot().borrow_mut().remove_doc(doc_id);
    }
}

/// Computes the font size (always `<= font.size`) and per-atom letter spacing that set `PAD`
/// (two `U+202F` spaces in `font`) to `pad` points per side, matching CSS `padding: 0 <pad>px`
/// without altering line height or baseline on native, web, or fallback fonts lacking `U+202F`.
fn pad_style(
    font: TextStyle,
    pad: f32,
    pre_metrics: Option<crate::MetricsKey>,
) -> (PadStyle, Option<crate::MetricsKey>) {
    let pad = if pad.is_finite() { pad.max(0.0) } else { 0.0 };
    if pad == 0.0 || font.size <= 0.0 {
        return (PadStyle { size: Some(0.0), letter_spacing: (font.tracking != 0.0).then_some(0.0) }, None);
    }
    let key = pre_metrics.map(|mk| hash_of((font, pad.to_bits(), mk)));
    let styles = pad_styles_slot();
    if let Some(cached) = key.and_then(|k| styles.borrow().0.get(&k).copied()) {
        return (cached, pre_metrics);
    }
    // Measure with `tracking: 0.0` so `letter_spacing` (which replaces `style.tracking` while
    // keeping any font `trak` adjustment from the resolved font) yields exact `pad` width.
    let base_font = TextStyle { tracking: 0.0, ..font };
    let probe = PAD.repeat(64);
    let wide = |size: f32| {
        let w = rune::text::measure(&probe, &[], TextStyle { size, ..base_font }, None).0 / 64.0;
        if w.is_finite() { w.max(0.0) } else { 0.0 }
    };
    let base_w = wide(font.size);
    let at_body_size = || {
        let ls = (pad - base_w) * 0.5;
        PadStyle { size: None, letter_spacing: (ls != 0.0 || font.tracking != 0.0).then_some(ls) }
    };
    let style = if pad >= base_w {
        at_body_size()
    } else {
        // Solved twice: a variable font's optical size moves its spaces' widths with the size.
        let first = (font.size * pad / base_w.max(0.1)).min(font.size);
        let size = (first * pad / wide(first).max(0.1)).min(font.size);
        if size >= font.size {
            at_body_size()
        } else {
            PadStyle { size: Some(size), letter_spacing: (font.tracking != 0.0).then_some(0.0) }
        }
    };
    if let Some((k, mk)) = key.zip(pre_metrics).filter(|&(_, mk)| Some(mk) == crate::settled_metrics_key(mk.0)) {
        let mut guard = styles.borrow_mut();
        if guard.0.len() >= 64 { guard.0.clear(); }
        guard.0.insert(k, style);
        return (style, Some(mk));
    }
    (style, None)
}

/// How [`Renderer::para`] breaks and aligns lines of a paragraph.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::markdown) enum ParaJustify {
    /// Greedy line breaks, ragged right (default, headings, and block quotes with inline code).
    Ragged,
    /// Greedy line breaks with flush-justified closed lines and non-breaking code/link atoms:
    /// avoids re-running global total-fit reflow on an actively extending streaming tail.
    Greedy,
    /// Total-fit (Knuth–Plass) justification with non-breaking code/link atoms.
    TotalFit,
}

#[cfg(test)]
thread_local! {
    static PARA_JUSTIFY_LOG: RefCell<Option<Vec<(String, ParaJustify)>>> = const { RefCell::new(None) };
}

#[cfg(test)]
fn record_para_justify(text: &str, mode: ParaJustify) {
    PARA_JUSTIFY_LOG.with(|log| {
        if let Some(entries) = log.borrow_mut().as_mut() {
            entries.push((text.to_owned(), mode));
        }
    });
}

#[cfg(test)]
pub(in crate::markdown) fn capture_para_justifies<R>(f: impl FnOnce() -> R) -> (R, Vec<(String, ParaJustify)>) {
    struct Reset(Option<Vec<(String, ParaJustify)>>);
    impl Drop for Reset {
        fn drop(&mut self) {
            PARA_JUSTIFY_LOG.with(|log| *log.borrow_mut() = self.0.take());
        }
    }
    let prev = PARA_JUSTIFY_LOG.with(|log| log.borrow_mut().replace(Vec::new()));
    let guard = Reset(prev);
    let out = f();
    let captured = PARA_JUSTIFY_LOG.with(|log| log.borrow_mut().take()).unwrap_or_default();
    drop(guard);
    (out, captured)
}

/// Whether the document's trailing `Block::Para` has already been closed by a terminated blank
/// line (or empty quote line inside a block quote) in `src`, so further streamed appends cannot
/// extend it.
pub(in crate::markdown) fn tail_para_closed(src: &str, map: Option<&SpanMap>, quoted: bool) -> bool {
    let Some(end) = map.and_then(|m| m.0.iter().map(|e| e.src_end as usize).max()) else {
        return false;
    };
    let Some(rest) = src.get(end..) else {
        return false;
    };
    let Some(after_line) = rest.find('\n').map(|i| &rest[i + 1..]) else {
        return false;
    };
    let Some(last_nl) = after_line.rfind('\n') else {
        return false;
    };
    after_line[..last_nl].split('\n').any(|line| {
        line.trim_end_matches('\r')
            .bytes()
            .all(|b| matches!(b, b' ' | b'\t') || (quoted && b == b'>'))
    })
}

/// Evaluates [`tail_para_closed`] once for the document's single trailing `open_tail` paragraph
/// while `src` is borrowed, so `'static` virtual closures never need to retain or copy `src`.
pub(in crate::markdown) fn doc_tail_para_closed(src: &str, blocks: &[Block], maps: &[BlockMap]) -> bool {
    let mut cur_blocks = blocks;
    let mut cur_maps = maps;
    let mut quoted = false;
    loop {
        let Some(last) = cur_blocks.last() else { return false };
        let last_map = cur_maps.get(cur_blocks.len() - 1);
        match last {
            Block::Para(_) => {
                let map = match last_map {
                    Some(BlockMap::Inline(m)) => Some(m),
                    _ => None,
                };
                return tail_para_closed(src, map, quoted);
            }
            Block::Quote(inner) => {
                quoted = true;
                cur_blocks = inner;
                cur_maps = match last_map {
                    Some(BlockMap::Quote(m, _)) => m.as_slice(),
                    _ => &[],
                };
            }
            Block::List { items, .. } => {
                let Some(last_item) = items.last() else { return false };
                cur_blocks = last_item;
                cur_maps = match last_map {
                    Some(BlockMap::List(m)) => m.last().map_or(&[][..], Vec::as_slice),
                    _ => &[],
                };
            }
            _ => return false,
        }
    }
}

/// What a justified paragraph keeps whole: each inline code span with its padding, and each
/// link's label. Strictly overlapping spans merge, and touching `Code`/`CodePad` pieces of the
/// same code span stay joined, while touching distinct atoms (such as adjacent links) stay
/// separate so a wrap opportunity at their boundary stays open. Any leading `U+200B` inside an
/// opening `CodePad` is excluded because UAX #14 breaks *after* `U+200B`.
pub(in crate::markdown) fn atoms(inl: &Inline) -> Vec<std::ops::Range<usize>> {
    const LINK: u8 = 0;
    const CODE: u8 = 1;
    const CODE_PAD: u8 = 2;

    fn atom_span(text: &str, (a, b, style): (u32, u32, Style)) -> Option<(usize, usize, u8)> {
        let kind = match style {
            Style::Link => LINK,
            Style::Code => CODE,
            Style::CodePad => CODE_PAD,
            _ => return None,
        };
        let (mut a, b) = (a as usize, b as usize);
        if kind == CODE_PAD && text.get(a..b).is_some_and(|s| s.starts_with('\u{200b}')) {
            a += '\u{200b}'.len_utf8();
        }
        (a < b).then_some((a, b, kind))
    }

    fn push_atom(out: &mut Vec<std::ops::Range<usize>>, end_mask: &mut u8, a: usize, b: usize, kind: u8) {
        let joins = (kind == CODE && *end_mask & CODE_PAD != 0) || (kind == CODE_PAD && *end_mask & CODE != 0);
        match out.last_mut() {
            Some(last) if a < last.end || (a == last.end && joins) => {
                if b > last.end {
                    last.end = b;
                    *end_mask = kind;
                } else if b == last.end {
                    *end_mask |= kind;
                }
            }
            _ => {
                out.push(a..b);
                *end_mask = kind;
            }
        }
    }

    let mut out: Vec<std::ops::Range<usize>> = Vec::new();
    let mut prev_key = (0usize, false);
    let mut end_mask = 0u8;
    let mut sorted = true;
    for &span in &inl.spans {
        let Some((a, b, kind)) = atom_span(&inl.text, span) else {
            continue;
        };
        let key = (a, kind == LINK);
        if key < prev_key {
            sorted = false;
            break;
        }
        prev_key = key;
        push_atom(&mut out, &mut end_mask, a, b, kind);
    }
    if !sorted {
        out.clear();
        let mut spans: Vec<(usize, usize, u8)> =
            inl.spans.iter().copied().filter_map(|span| atom_span(&inl.text, span)).collect();
        spans.sort_unstable_by_key(|&(a, b, kind)| (a, kind == LINK, b));
        end_mask = 0;
        for (a, b, kind) in spans {
            push_atom(&mut out, &mut end_mask, a, b, kind);
        }
    }
    out
}

impl Renderer<'_> {
    /// `e`, the document's last paragraph, showing only its first `lines` lines
    /// ([`Markdown::reveal_lines`]).
    pub(in crate::markdown) fn revealing(&self, e: El, lines: f32) -> El {
        let line = if self.flow.get().lists > 0 { self.s.list_body().line_px() } else { self.s.body.line_px() };
        let fade = if lines.fract() > 0.0 { line * 0.75 } else { 0.0 };
        col().w_full().max_h(lines * line).clip_fade(0.0, 0.0, 0.0, fade).child(e)
    }

    #[cfg(test)]
    pub(in crate::markdown) fn spans(&self, inl: &Inline, font: TextStyle) -> Vec<Span> {
        let (resolved, code_ranges) = self.resolve_links_with_code(inl);
        let shortcuts = self.shortcut_hits(&resolved);
        let link_pills = self.resolve_link_pills(&resolved);
        self.spans_resolved_with_shortcuts(&resolved, &code_ranges, &shortcuts, &link_pills, font).0
    }

    fn pad_style_for(&self, font: TextStyle) -> PadStyle {
        self.pad_style_for_key(font, crate::metrics_key())
    }

    fn pad_style_for_key(&self, font: TextStyle, pre_metrics: Option<crate::MetricsKey>) -> PadStyle {
        if let Some(mk) = pre_metrics && let Some(ps) = self.pad_cache.get(font, mk) {
            return ps;
        }
        let (ps, settled) = pad_style(font, self.s.inline_code_pad, pre_metrics);
        if let Some(mk) = settled { self.pad_cache.insert(font, mk, ps); }
        ps
    }

    pub(in crate::markdown) fn spans_resolved_with_shortcuts(
        &self,
        inl: &Inline,
        code_ranges: &[(usize, usize)],
        shortcuts: &[super::super::shortcuts::ShortcutHit],
        link_pills: &[(usize, usize, rune::PillStyle, Option<rune::Pixels>)],
        font: TextStyle,
    ) -> (Vec<Span>, Vec<rune::SpanStyle>) {
        if inl.spans.is_empty() { return (Vec::new(), Vec::new()); }
        let s = &self.s;
        let base = font.size;
        let mut pending_link: Option<Span> = None;
        let mut links: Vec<Span> = Vec::new();
        if !inl.links.is_empty() {
            let mut it = inl.spans.iter().filter(|s| matches!(s.2, Style::Link));
            if let Some(&(a32, b32, _)) = it.next() {
                let has_code = inl.spans.iter().any(|s| s.2 == Style::Code);
                let make_link = |a, b, cs: &link_icon::CodeSpans| {
                    if links::is_link_pill(link_pills, a, b) { Span::new(a, b) } else { self.link_span_in(a, b, inl, code_ranges, cs) }
                };
                if it.next().is_none() {
                    let (a, b) = (a32 as usize, b32 as usize);
                    let in_code = has_code
                        && code_ranges.binary_search(&(a, b)).is_err()
                        && inl.spans.iter().any(|&(ca, cb, st)| st == Style::Code && ca <= a32 && b32 <= cb);
                    pending_link = Some(if in_code {
                        make_link(a, b, &link_icon::CodeSpans::from_inline(inl))
                    } else {
                        make_link(a, b, &link_icon::CodeSpans::empty())
                    });
                } else {
                    let cs = if has_code { link_icon::CodeSpans::from_inline(inl) } else { link_icon::CodeSpans::empty() };
                    links = inl.spans.iter().filter(|s| matches!(s.2, Style::Link)).map(|&(a, b, _)| make_link(a as usize, b as usize, &cs)).collect();
                    if !links.is_sorted_by_key(|l| (l.start, l.end)) { links.sort_unstable_by_key(|l| (l.start, l.end)); }
                }
            }
        }
        let single_meta = pending_link.as_ref().map(|l| (l.start, l.end, l.size, l.color.is_some()));
        let mut inline_colors = Vec::new();
        let (mut strong_colored_end, mut em_colored_end) = (0u32, 0u32);
        let mut rest = Vec::with_capacity(inl.spans.len());
        // Code keeps its own weight/ink in bold text, so defer it only when a later non-link span
        // starts before a code span ends; disjoint code stays in `rest` so `spans_already_flat` hits.
        let mut code_end = 0u32;
        let defer_code = inl.spans.iter().any(|&(a, b, st)| match st {
            Style::Code => { code_end = code_end.max(b); false }
            Style::Strong | Style::Em | Style::CodePad => a < code_end,
            Style::Strike | Style::Link | Style::Math => false,
        });
        let mut code = Vec::new();
        let mut span_styles = Vec::new();
        let mut cached_pad: Option<PadStyle> = None;
        for &(a32, b32, st) in &inl.spans {
            if matches!(st, Style::Link | Style::Strike | Style::Math) { continue; }
            let (a, b) = (a32 as usize, b32 as usize);
            if !shortcuts.is_empty() {
                if st == Style::Code && shortcuts.iter().any(|h| h.code_range == (a..b)) { continue; }
                if st == Style::CodePad && shortcuts.iter().any(|h| h.matches_pad(a..b)) { continue; }
            }
            let in_link = match single_meta {
                Some(info) => (info.0 <= a32 && b32 <= info.1).then_some(info),
                None => links
                    .partition_point(|l| l.start <= a32)
                    .checked_sub(1)
                    .and_then(|i| links.get(i))
                    .filter(|l| b32 <= l.end)
                    .map(|l| (l.start, l.end, l.size, l.color.is_some())),
            };
            let mut sp = Span::new(a, b);
            match st {
                Style::Code => {
                    sp.mono = true;
                    sp.weight = Some(s.inline_code_weight);
                    if let Some(color) = self.code_link_color_in(a, b, code_ranges, &inl.links) {
                        sp.size = Some(base * s.inline_code_scale);
                        sp.color = Some(color);
                    } else {
                        let in_outer_link = in_link.filter(|l| l.0 < a32 || b32 < l.1);
                        sp.size = Some(in_outer_link.and_then(|l| l.2).unwrap_or(base) * s.inline_code_scale);
                        // Code inside an enclosing outer link reads as part of the link's label: it
                        // inherits the link's colour, underline and hover with no code-pill
                        // background or padding. Autolinked URLs inside an inline code span keep
                        // their code-pill look.
                        if in_outer_link.is_none() {
                            sp.color = s.inline_code_text;
                            sp = sp.bg(s.code_bg, s.inline_code_pad);
                        }
                    }
                    if !s.code_block.features.is_empty() {
                        let ss = rune::SpanStyle::new(a, b).features_css(s.code_block.features);
                        if !ss.span_features().is_empty() { span_styles.push(ss); }
                    }
                    if defer_code { code.push(sp); continue; }
                }
                Style::CodePad => {
                    if in_link.is_none() {
                        let ps = *cached_pad.get_or_insert_with(|| self.pad_style_for(font));
                        sp.size = ps.size;
                        if let Some(ls) = ps.letter_spacing
                            && let Some(rel) = inl.text.get(a..b).and_then(|slice| slice.find(PAD))
                        {
                            span_styles.push(rune::SpanStyle::new(a + rel, a + rel + PAD.len()).letter_spacing(ls));
                        }
                    }
                }
                Style::Strong | Style::Em => {
                    let (color, other_end, own_end) = match st {
                        Style::Strong => {
                            sp.weight = Some(s.strong_weight);
                            (s.strong_color, em_colored_end, &mut strong_colored_end)
                        }
                        Style::Em => {
                            sp.italic = true;
                            (s.emphasis_color, strong_colored_end, &mut em_colored_end)
                        }
                        _ => unreachable!(),
                    };
                    if let Some(color) = color {
                        let overlaps = match single_meta {
                            Some((ls, le, _, _)) => a32 < le && ls < b32,
                            None => links.get(links.partition_point(|l| l.end <= a32)).is_some_and(|l| l.start < b32),
                        };
                        if in_link.is_some_and(|l| l.3) {
                            // Inside a coloured link: keep the link's ink.
                        } else if overlaps || a32 < other_end {
                            // Emit the colour before links and inner emphasis spans so nested
                            // links/emphasis keep their own ink while this span still sets
                            // weight/italic across the whole run.
                            inline_colors.push(Span::new(a, b).color(color));
                            *own_end = (*own_end).max(b32);
                        } else {
                            sp.color = Some(color);
                            *own_end = (*own_end).max(b32);
                        }
                    }
                }
                Style::Strike | Style::Link | Style::Math => unreachable!(),
            }
            if let Some(l) = pending_link.take_if(|l| l.start < sp.end) { rest.push(l); }
            rest.push(sp);
        }
        if let Some(l) = pending_link { rest.push(l); }
        if !inline_colors.is_empty() { inline_colors.reverse(); }
        let mut out = if links.is_empty() {
            rest
        } else {
            // `links` is sorted by `start`, and `rest` ends are monotonic relative to link starts:
            // emitting every link with `l.start < sp.end` before `sp` places each link ahead of
            // any overlapping emphasis while keeping disjoint spans in byte order.
            let mut merged = Vec::with_capacity(inline_colors.len() + links.len() + rest.len() + code.len());
            merged.append(&mut inline_colors);
            let mut links_iter = links.into_iter().peekable();
            for sp in rest {
                while let Some(l) = links_iter.next_if(|l| l.start < sp.end) {
                    merged.push(l);
                }
                merged.push(sp);
            }
            merged.extend(links_iter);
            merged
        };
        if !inline_colors.is_empty() {
            inline_colors.extend(out);
            out = inline_colors;
        }
        out.extend(code);
        (out, span_styles)
    }

    /// Resolves `hl` against [`MarkdownStyle`] into a [`TextHighlight`] template (range `0..0`).
    fn text_highlight_template(&self, idx: usize, hl: &Highlight) -> TextHighlight {
        let base = self.s.find_highlight_colors();
        let (def_bg, def_fg, def_ring) = if hl.current {
            (base.current_bg, base.current_fg, base.current_ring)
        } else {
            (base.bg, base.fg, base.ring)
        };
        let custom = hl.custom();
        let bg = custom.and_then(|c| c.bg).unwrap_or(def_bg);
        let fg = custom.and_then(|c| c.fg).or(def_fg);
        let ring = custom.and_then(|c| c.ring).or(def_ring);
        let key = custom.and_then(|c| c.key.clone()).unwrap_or_else(|| Markdown::highlight_key(idx));
        let mut th = crate::tokens::find_highlight::apply_highlight_paint(
            TextHighlight::new(0..0, bg).mark(true).key(key),
            fg,
            ring,
        );
        if let Some(c) = custom {
            if let Some(pad) = c.pad {
                th = th.pad(pad);
            }
            if let Some(radius) = c.radius {
                th = th.radius(radius);
            }
            if let Some(vpad) = c.vpad {
                th = th.vpad(vpad);
            }
        }
        th
    }

    pub(in crate::markdown) fn text_highlights_ranked(&self, text: &str, map: Option<&SpanMap>) -> Vec<(TextHighlight, u8)> {
        let Some(map) = map.filter(|_| !self.highlights.is_empty()) else { return Vec::new() };
        let mut out = Vec::new();
        for (idx, (src_ranges, hl)) in self.highlights.iter().enumerate() {
            let mapped = map.map_ranges(src_ranges, text);
            let Some((last, prefix)) = mapped.split_last() else { continue };
            let rank = if hl.current {
                3
            } else if let Some(c) = hl.custom() {
                if c.key.is_some() { 2 } else if c.ring.is_some() { 1 } else { 0 }
            } else {
                0
            };
            let base = self.text_highlight_template(idx, hl);
            out.reserve(mapped.len());
            for r in prefix {
                out.push((base.clone().with_range(r.clone()), rank));
            }
            out.push((base.with_range(last.clone()), rank));
        }
        out
    }

    /// Emits paint-only chip highlights behind [`Markdown::code_link`] spans when
    /// [`MarkdownStyle::linked_code_chip`] is configured (skipping links drawn as pills).
    pub(in crate::markdown) fn linked_code_chip_highlights(
        &self,
        code_ranges: &[(usize, usize)],
        link_pills: &[(usize, usize, rune::PillStyle, Option<rune::Pixels>)],
    ) -> Vec<(TextHighlight, u8)> {
        let Some(chip) = self.s.linked_code_chip else { return Vec::new() };
        if code_ranges.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(code_ranges.len());
        for &(a, b) in code_ranges {
            if links::is_link_pill(link_pills, a, b) {
                continue;
            }
            let th = TextHighlight::new(a..b, chip.fill)
                .pad(self.s.inline_code_pad)
                .vpad(chip.vpad)
                .radius(chip.radius);
            out.push((th, 0u8));
        }
        out
    }

    pub(in crate::markdown) fn text_highlights_for(&self, text: &str, map: Option<&SpanMap>) -> Vec<TextHighlight> {
        self.text_highlights_ranked(text, map).into_iter().map(|(th, _)| th).collect()
    }

    /// `e`, a text, selectable when the markdown is (after its links, so it shows the I-beam).
    pub(in crate::markdown) fn select(&self, e: El) -> El {
        if self.selectable { let e = e.selectable(true).drag_selection(self.drag_selection).selection_color(self.s.selection); match &self.word_at { Some(w) => (w.wire)(e), None => e } } else { e }
    }

    /// `e`, the text of `inl` (already resolved via [`Self::resolve_links_with_code`]), with its
    /// strikethroughs, highlights, links and selectable, copying without inline code's padding.
    pub(in crate::markdown) fn select_inline_resolved(
        &self,
        mut e: El,
        inl: &Inline,
        code_ranges: &[(usize, usize)],
        link_pills: &[(usize, usize, rune::PillStyle, Option<rune::Pixels>)],
        highlights: Vec<TextHighlight>,
    ) -> El {
        for &(a, b, st) in &inl.spans {
            if matches!(st, Style::Strike) {
                e = e.strike(a as usize, b as usize, None);
            }
        }
        let e = self.select(self.wire_link_resolved(self.link_icons(e, inl, link_pills), inl, code_ranges, link_pills, highlights));
        if !self.selectable { return e; }
        inl.spans.iter().filter(|s| matches!(s.2, Style::CodePad)).fold(e, |e, s| e.uncopied(s.0 as usize..s.1 as usize))
    }

    pub(in crate::markdown) fn with_reveal(&self, e: El) -> El {
        let e = if self.reveal >= 0.0 {
            e.reveal(self.reveal)
        } else if self.has_streaming_motion() {
            e.reveal(0.0)
        } else {
            return e;
        };
        if self.reveal_unit != rune::RevealUnit::Word {
            e.reveal_unit(self.reveal_unit)
        } else {
            e
        }
    }

    /// `e`, the text of `inl` in `font`, with each inline math drawn over its source once it has
    /// rendered in `ink`. Until then, or when it fails, the source shows as written.
    pub(in crate::markdown) fn with_math(&self, e: El, inl: &Inline, font: TextStyle, ink: Color) -> El {
        if !inl.spans.iter().any(|&(_, _, st)| st == Style::Math) {
            return e;
        }
        if let Some(renderer) = self.renderers.as_ref().and_then(|r| r.inline_math_renderer()) {
            let ctx = InlineMathContext { style: self.s, font, ink, scale: self.s.math_scale };
            let mut e = e;
            for &(a, b, st) in &inl.spans {
                let (a, b) = (a as usize, b as usize);
                let Some(raw) = (st == Style::Math).then(|| inl.text.get(a..b)).flatten() else { continue };
                if let Some(image) = renderer(raw, &ctx) {
                    e = e.inline_image(a..b, image);
                }
            }
            return e;
        }
        if let Some(renderer) = renderers::global_inline_math_renderer() {
            let ctx = InlineMathContext { style: self.s, font, ink, scale: self.s.math_scale };
            let mut e = e;
            for &(a, b, st) in &inl.spans {
                let (a, b) = (a as usize, b as usize);
                let Some(raw) = (st == Style::Math).then(|| inl.text.get(a..b)).flatten() else { continue };
                if let Some(image) = renderer(raw, &ctx) {
                    e = e.inline_image(a..b, image);
                }
            }
            return e;
        }
        #[cfg(feature = "math")]
        {
            let mut e = e;
            for &(a, b, st) in &inl.spans {
                let (a, b) = (a as usize, b as usize);
                let Some(raw) = (st == Style::Math).then(|| inl.text.get(a..b)).flatten() else { continue };
                let size = font.size * INLINE_MATH_SIZE;
                if let crate::math::MathStatus::Ready(r) = crate::math::poll_inline(raw, size, ink, self.s.math_scale) {
                    let m = r.margin_pt;
                    let image = rune::InlineImage::new(r.pixels, r.width_pt - 2.0 * m, r.baseline_pt - m, r.height_pt - r.baseline_pt - m);
                    e = e.inline_image(a..b, image.bleed(m));
                }
            }
            e
        }
        #[cfg(not(feature = "math"))]
        {
            e
        }
    }

    /// Justification mode for a `Block::Para`: keeps greedy breaks on an actively growing
    /// streaming tail (without [`Markdown::reveal_lines`]) and preserves greedy breaks when that
    /// same paragraph settles via `streaming(true) -> streaming(false)`, while applying total-fit
    /// to settled blocks, blank-line-closed paragraphs, static documents, and line-revealed tails.
    pub(in crate::markdown) fn para_justify(&self, open_tail: bool, block_key: &str, map: Option<&SpanMap>, text: &str) -> ParaJustify {
        if !self.justify {
            return ParaJustify::Ragged;
        }
        let flow = self.flow.get();
        let live_tail = open_tail
            && self.streaming
            && self.reveal_lines.is_none()
            && (self.input_transform.is_some() || !self.tail_para_closed);
        if live_tail {
            if !(cfg!(debug_assertions) && rune::memo::is_verifying()) && let Some(doc_id) = self.doc_id {
                let para_key = greedy_para_key(
                    doc_id,
                    self.current_top_block.get(),
                    block_key,
                    flow,
                    map,
                    text,
                );
                greedy_streamed_slot().borrow_mut().record(doc_id, para_key);
            }
            return ParaJustify::Greedy;
        }
        if open_tail && self.reveal_lines.is_none() && let Some(doc_id) = self.doc_id {
            if self.streaming {
                clear_streamed_greedy_doc(Some(doc_id));
            } else if self.settled_greedy_tail {
                let para_key = greedy_para_key(
                    doc_id,
                    self.current_top_block.get(),
                    block_key,
                    flow,
                    map,
                    text,
                );
                if greedy_streamed_slot().borrow().matches(doc_id, para_key) {
                    return ParaJustify::Greedy;
                }
                clear_streamed_greedy_doc(Some(doc_id));
            }
        }
        ParaJustify::TotalFit
    }

    pub(in crate::markdown) fn para(&self, kind: InlineBlockKind, inl: &Inline, map: Option<&SpanMap>, style: TextStyle, color: Color, justify: ParaJustify) -> El {
        let (resolved, code_ranges) = self.resolve_links_with_code(inl);
        let shortcuts = self.shortcut_hits(&resolved);
        let link_pills = self.resolve_link_pills(&resolved);
        let mut highlights = self.linked_code_chip_highlights(&code_ranges, &link_pills);
        highlights.extend(self.text_highlights_ranked(&inl.text, map));
        // Lines keep their own 22.4 points, as a page's do, so a long list doesn't drift a
        // point per item. Unjustified prose stays greedy; opted-in justification also keeps
        // greedy breaks on an actively growing streaming tail so earlier closed lines stay put
        // until the paragraph closes, then applies total-fit justification.
        let (mut spans, span_styles) = self.spans_resolved_with_shortcuts(&resolved, &code_ranges, &shortcuts, &link_pills, style);
        let images = map.map_or(&[][..], |m| &*m.1);
        let mut decor = self.inline_decorations(kind, &resolved, images, &shortcuts, style, color);
        if let Some(d) = &mut decor {
            spans.append(&mut d.spans);
            highlights.extend(d.highlights.drain(..).map(|th| (th, 0u8)));
        }
        let mut e = rich(inl.text.clone(), spans).font(style).color(color).exact_lines().word_break(self.word_break);
        if !span_styles.is_empty() {
            e = e.span_styles(span_styles);
        }
        let code = inl.spans.iter().any(|s| matches!(s.2, Style::Code));
        let effective = if inl.text.contains(' ') && !(code && self.flow.get().quoted) {
            justify
        } else {
            ParaJustify::Ragged
        };
        #[cfg(test)]
        record_para_justify(&inl.text, effective);
        e = match effective {
            ParaJustify::TotalFit => e.justify_total_fit().no_wrap_ranges(atoms(&resolved)),
            ParaJustify::Greedy => e.justify().wrap_greedy().no_wrap_ranges(atoms(&resolved)),
            ParaJustify::Ragged => super::hyphens::apply_inline_code_hyphens(e.wrap_greedy(), self.s.inline_code_keep_hyphens, &resolved, &shortcuts),
        };
        if self.wrap_anywhere {
            e = e.wrap_anywhere();
        }
        let e = links::apply_link_pills(e, &link_pills);
        let e = self.with_shortcuts(self.with_emoji(self.with_math(e, inl, style, color), inl, style), &shortcuts, &resolved, &highlights, style, color);
        let e = self.with_inline_decorations(e, decor);
        let e = self.with_reveal(e).w_full();
        let e = bidi::apply_inline_bidi(e, inl);
        // A copy puts a blank line around a paragraph, one newline around a list item's first
        // with its marker before it.
        let e = match self.flow.get().lead {
            Some((cols, lead, before)) => e.copy_prefix(lead.copy_prefix(cols)).copy_breaks(before, 1),
            None => e.copy_breaks(2, 2),
        };
        self.select_inline_resolved(e, &resolved, &code_ranges, &link_pills, highlights.into_iter().map(|(th, _)| th).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference_spans(
        r: &Renderer<'_>,
        inl: &Inline,
        code_ranges: &[(usize, usize)],
        link_pills: &[(usize, usize, rune::PillStyle, Option<rune::Pixels>)],
        font: TextStyle,
    ) -> (Vec<Span>, Vec<rune::SpanStyle>) {
        let s = &r.s;
        let base = font.size;
        let mut links: Vec<Span> = if inl.links.is_empty() {
            Vec::new()
        } else {
            let code_spans = link_icon::CodeSpans::from_inline(inl);
            inl.spans
                .iter()
                .filter(|s| matches!(s.2, Style::Link))
                .map(|&(a, b, _)| {
                    let (a, b) = (a as usize, b as usize);
                    if links::is_link_pill(link_pills, a, b) {
                        Span::new(a, b)
                    } else {
                        r.link_span_in(a, b, inl, code_ranges, &code_spans)
                    }
                })
                .collect()
        };
        if !links.is_sorted_by_key(|l| (l.start, l.end)) {
            links.sort_unstable_by_key(|l| (l.start, l.end));
        }
        let mut inline_colors = Vec::new();
        let (mut strong_colored_end, mut em_colored_end) = (0u32, 0u32);
        let mut rest = Vec::with_capacity(inl.spans.len());
        let mut code = Vec::new();
        let mut span_styles = Vec::new();
        let mut cached_pad: Option<PadStyle> = None;
        for &(a32, b32, st) in &inl.spans {
            if matches!(st, Style::Link | Style::Strike | Style::Math) {
                continue;
            }
            let (a, b) = (a32 as usize, b32 as usize);
            let in_link = links
                .partition_point(|l| l.start <= a32)
                .checked_sub(1)
                .and_then(|i| links.get(i))
                .filter(|l| b32 <= l.end);
            let mut sp = Span::new(a, b);
            match st {
                Style::Code => {
                    sp.mono = true;
                    sp.weight = Some(s.inline_code_weight);
                    if let Some(color) = r.code_link_color_in(a, b, code_ranges, &inl.links) {
                        sp.size = Some(base * s.inline_code_scale);
                        sp.color = Some(color);
                    } else {
                        let in_outer_link = in_link.filter(|l| l.start < a32 || b32 < l.end);
                        let link_base = in_outer_link.and_then(|l| l.size).unwrap_or(base);
                        sp.size = Some(link_base * s.inline_code_scale);
                        if in_outer_link.is_none() {
                            sp.color = s.inline_code_text;
                            sp = sp.bg(s.code_bg, s.inline_code_pad);
                        }
                    }
                    if !s.code_block.features.is_empty() {
                        let ss = rune::SpanStyle::new(a, b).features_css(s.code_block.features);
                        if !ss.span_features().is_empty() {
                            span_styles.push(ss);
                        }
                    }
                    code.push(sp);
                    continue;
                }
                Style::CodePad => {
                    if in_link.is_none() {
                        let ps = *cached_pad
                            .get_or_insert_with(|| pad_style(font, s.inline_code_pad, crate::metrics_key()).0);
                        sp.size = ps.size;
                        if let Some(ls) = ps.letter_spacing
                            && let Some(rel) = inl.text.get(a..b).and_then(|slice| slice.find(PAD))
                        {
                            let pad_start = a + rel;
                            span_styles.push(rune::SpanStyle::new(pad_start, pad_start + PAD.len()).letter_spacing(ls));
                        }
                    }
                }
                Style::Strong | Style::Em => {
                    let (color, other_end, own_end) = match st {
                        Style::Strong => {
                            sp.weight = Some(s.strong_weight);
                            (s.strong_color, em_colored_end, &mut strong_colored_end)
                        }
                        Style::Em => {
                            sp.italic = true;
                            (s.emphasis_color, strong_colored_end, &mut em_colored_end)
                        }
                        _ => unreachable!(),
                    };
                    if let Some(color) = color {
                        if in_link.is_some_and(|l| l.color.is_some()) {
                            // Keep the link's ink.
                        } else if links
                            .get(links.partition_point(|l| l.end <= a32))
                            .is_some_and(|l| l.start < b32)
                            || a32 < other_end
                        {
                            inline_colors.push(Span::new(a, b).color(color));
                            *own_end = (*own_end).max(b32);
                        } else {
                            sp.color = Some(color);
                            *own_end = (*own_end).max(b32);
                        }
                    }
                }
                Style::Strike | Style::Link | Style::Math => unreachable!(),
            }
            rest.push(sp);
        }
        if !inline_colors.is_empty() {
            inline_colors.reverse();
        }
        let mut out = if links.is_empty() {
            rest
        } else {
            let mut merged = Vec::with_capacity(inline_colors.len() + links.len() + rest.len() + code.len());
            merged.append(&mut inline_colors);
            let mut links_iter = links.into_iter().peekable();
            for sp in rest {
                while let Some(l) = links_iter.next_if(|l| l.start < sp.end) {
                    merged.push(l);
                }
                merged.push(sp);
            }
            merged.extend(links_iter);
            merged
        };
        if !inline_colors.is_empty() {
            inline_colors.extend(out);
            out = inline_colors;
        }
        out.extend(code);
        (out, span_styles)
    }

    #[test]
    fn pad_cache_hits_and_invalidates_on_metrics_key() {
        let md = Markdown::new("");
        let style = MarkdownStyle::neutral(true);
        let new_r = || super::super::test_renderer(&md, &style, Rc::new(Vec::new()), Rc::new(Vec::new()));
        let clear = |r: &Renderer<'_>| {
            for slot in &r.pad_cache.slots {
                slot.set(None);
            }
        };
        let r = new_r();
        let font = style.body;
        let sentinel = PadStyle { size: Some(123.5), letter_spacing: Some(4.25) };

        // (a) Hit on the same `(font, MetricsKey)`.
        let initial = r.pad_style_for(font);
        let mk = crate::metrics_key().expect("settled metrics key");
        assert_eq!(r.pad_style_for(font), initial);
        clear(&r);
        r.pad_cache.slots[0].set(Some((font, mk, sentinel)));
        assert_eq!(r.pad_style_for(font), sentinel);

        // (b) Miss/invalidation when `mk.1` (`metrics_stamp`) changes while `mk.0` is unchanged.
        for stale_stamp in [
            (mk.0, (mk.1.0.wrapping_add(1), mk.1.1)),
            (mk.0, (mk.1.0, mk.1.1.wrapping_add(1))),
        ] {
            clear(&r);
            r.pad_cache.slots[0].set(Some((font, stale_stamp, sentinel)));
            let refreshed = r.pad_style_for(font);
            assert_ne!(refreshed, sentinel);
            assert_eq!(refreshed, pad_style(font, style.inline_code_pad, crate::metrics_key()).0);
        }

        // (c) Miss/invalidation when `mk.0` (`font_epoch`) changes.
        clear(&r);
        r.pad_cache.slots[0].set(Some((font, (mk.0.wrapping_sub(1), mk.1), sentinel)));
        let refreshed = r.pad_style_for(font);
        assert_ne!(refreshed, sentinel);
        assert_eq!(refreshed, pad_style(font, style.inline_code_pad, crate::metrics_key()).0);

        let mk_before = crate::metrics_key().expect("settled metrics key");
        clear(&r);
        r.pad_cache.slots[0].set(Some((font, mk_before, sentinel)));
        let _fonts = rune::text::with_families("Inter", "IBM Plex Mono");
        let mk_after = crate::metrics_key().expect("settled metrics key");
        assert_ne!(mk_after.0, mk_before.0);
        let after = r.pad_style_for(font);
        assert_ne!(after, sentinel);
        assert_eq!(after, pad_style(font, style.inline_code_pad, Some(mk_after)).0);

        // (d) `None` `metrics_key()` bypasses both cache lookup and insertion; unsettled keys are not stored.
        let r_none = new_r();
        let live = r_none.pad_style_for_key(font, None);
        assert_eq!(live, pad_style(font, style.inline_code_pad, None).0);
        assert!(r_none.pad_cache.slots.iter().all(|s| s.get().is_none()));
        r_none.pad_cache.slots[0].set(Some((font, mk_after, sentinel)));
        assert_eq!(r_none.pad_style_for_key(font, None), live);
        assert_eq!(r_none.pad_cache.slots[0].get(), Some((font, mk_after, sentinel)));
        assert!(r_none.pad_cache.slots[1..].iter().all(|s| s.get().is_none()));

        let r_unsettled = new_r();
        let stale_same_epoch = (mk_after.0, (mk_after.1.0 ^ 0xffff_ffff, mk_after.1.1));
        assert_eq!(r_unsettled.pad_style_for_key(font, Some(stale_same_epoch)), live);
        assert!(r_unsettled.pad_cache.slots.iter().all(|s| s.get().is_none()));

        // (e) 4 distinct fonts fit concurrently; a 5th evicts slot 0 and stays bounded at 4 slots.
        let r4 = new_r();
        let fonts = [11.0, 12.0, 13.0, 14.0, 15.0].map(|sz| TextStyle::new(sz, 400.0));
        for (i, &f) in fonts[..4].iter().enumerate() {
            r4.pad_cache.insert(f, mk_after, PadStyle { size: Some(50.0 + i as f32), letter_spacing: None });
        }
        for (i, &f) in fonts[..4].iter().enumerate() {
            assert_eq!(r4.pad_style_for(f).size, Some(50.0 + i as f32));
        }
        r4.pad_cache.insert(fonts[4], mk_after, PadStyle { size: Some(54.0), letter_spacing: None });
        assert_eq!(r4.pad_style_for(fonts[4]).size, Some(54.0));
        assert_eq!(r4.pad_cache.get(fonts[0], mk_after), None);
        for (i, &f) in fonts[1..4].iter().enumerate() {
            assert_eq!(r4.pad_style_for(f).size, Some(51.0 + i as f32));
        }
        assert_eq!(r4.pad_cache.slots.iter().filter(|s| s.get().is_some()).count(), 4);
    }

    #[test]
    fn spans_resolved_fast_paths_match_reference() {
        let md = Markdown::new("")
            .code_link(Color::WHITE, |s| (s == "foo").then(|| "file:///foo".to_owned()))
            .link_pill(|u| (u == "pill:x").then(|| (rune::PillStyle::new(), None)));
        let empty = Inline::default();
        let em_ink = Color { r: 0.2, g: 0.8, b: 0.9, a: 1.0 };
        for strong_color in [None, Some(Color::WHITE)] {
            for emphasis_color in [None, Some(em_ink)] {
                let mut style = MarkdownStyle::neutral(true);
                style.strong_color = strong_color;
                style.emphasis_color = emphasis_color;
                let r = super::super::test_renderer(&md, &style, Rc::new(Vec::new()), Rc::new(Vec::new()));
                let font = style.body;
                assert_eq!(r.spans_resolved_with_shortcuts(&empty, &[], &[], &[], font), (Vec::new(), Vec::new()));

                for src in [
                    "Plain text",
                    "See [docs](https://example.com) today",
                    "Use `foo` and [docs](https://example.com) with `bar`.",
                    "Use `bar` and [docs](https://example.com) with `baz`.",
                    "See [`bar`](https://example.com) and `baz`.",
                    "Check `https://example.com` inline",
                    "Tag [x](pill:x) with `bar`",
                    "**bold [link](https://example.com) text**",
                    "*em [link](https://example.com) text*",
                    "[**bold link**](https://example.com)",
                    "[*em link*](https://example.com)",
                    "[a](https://a.example) and [b](https://b.example)",
                    "[a](https://a.example), `bar`, and [b](https://b.example)",
                    "**`bar`**",
                    "*`bar`*",
                    "**bold `bar`** and `baz`",
                    "*em `bar`* and `baz`",
                    "*em `foo` and `bar`*",
                    "[a `bar`](https://a.example) and `baz`",
                    "**bold** and `bar` and *em*",
                    "**bold *em* bold**",
                    "*em **bold** em*",
                    "***bold italic***",
                    "**_bold italic_**",
                    "**pre *em [link](https://example.com)* post**",
                    "*pre **bold [link](https://example.com)** post*",
                    "See [one](https://a.example), **bold *em***, and [two](https://b.example).",
                ] {
                    let Some(Block::Para(inl)) = parse(src).into_iter().next() else {
                        panic!("expected paragraph for {src:?}");
                    };
                    let inl = &inl;
                    let (resolved, code_ranges) = r.resolve_links_with_code(inl);
                    let link_pills = r.resolve_link_pills(&resolved);
                    let got = r.spans_resolved_with_shortcuts(&resolved, &code_ranges, &[], &link_pills, font);
                    let want = reference_spans(&r, &resolved, &code_ranges, &link_pills, font);
                    assert_eq!(
                        rune::text::flatten_spans(&got.0),
                        rune::text::flatten_spans(&want.0),
                        "spans src={src:?} strong_color={strong_color:?} emphasis_color={emphasis_color:?}",
                    );
                    assert_eq!(
                        got.1, want.1,
                        "span_styles src={src:?} strong_color={strong_color:?} emphasis_color={emphasis_color:?}",
                    );
                }

                let dangling_link = Inline {
                    text: "link".to_owned(),
                    spans: vec![(0, 4, Style::Link)],
                    links: Vec::new(),
                };
                assert_eq!(
                    r.spans_resolved_with_shortcuts(&dangling_link, &[], &[], &[], font),
                    reference_spans(&r, &dangling_link, &[], &[], font),
                );
            }
        }
    }

    #[test]
    fn disjoint_inline_code_emits_flat_spans_and_overlap_preserves_order() {
        let md = Markdown::new("");
        let em_ink = Color { r: 0.2, g: 0.8, b: 0.9, a: 1.0 };
        let style = MarkdownStyle::neutral(true)
            .strong_color(Color::WHITE)
            .emphasis_color(em_ink)
            .inline_code_text(Color::BLACK);
        let r = super::super::test_renderer(&md, &style, Rc::new(Vec::new()), Rc::new(Vec::new()));
        for src in [
            "`only`",
            "Use `foo` and `bar`.",
            "**bold** and `foo` and *em*",
            "See [docs](https://example.com) and `foo`.",
            "[a](https://a.example), `bar`, and [b](https://b.example)",
        ] {
            let Some(Block::Para(inl)) = parse(src).into_iter().next() else { panic!("{src:?}") };
            let spans = r.spans(&inl, style.body);
            assert!(rune::el::spans_already_flat(&spans), "expected flat spans for {src:?}: {spans:?}");
        }
        for src in ["**`foo`**", "[`foo`](https://example.com)", "**bold `foo`** and `bar`", "*em `foo`*"] {
            let Some(Block::Para(inl)) = parse(src).into_iter().next() else { panic!("{src:?}") };
            let (resolved, code_ranges) = r.resolve_links_with_code(&inl);
            let got = r.spans_resolved_with_shortcuts(&resolved, &code_ranges, &[], &[], style.body).0;
            let want = reference_spans(&r, &resolved, &code_ranges, &[], style.body).0;
            assert_eq!(rune::text::flatten_spans(&got), rune::text::flatten_spans(&want), "src={src:?}");
        }
        let synth = Inline {
            text: "abcdef".to_owned(),
            spans: vec![(0, 4, Style::Code), (2, 6, Style::Strong)],
            links: Vec::new(),
        };
        let got = r.spans_resolved_with_shortcuts(&synth, &[], &[], &[], style.body).0;
        let want = reference_spans(&r, &synth, &[], &[], style.body).0;
        assert_eq!(rune::text::flatten_spans(&got), rune::text::flatten_spans(&want));
    }
}
