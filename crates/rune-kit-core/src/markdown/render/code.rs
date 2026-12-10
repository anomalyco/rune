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

const STREAM_OVERFLOW_SLOTS: usize = 4;
const OVERFLOW_SENTINEL_LEN: usize = 16;

/// Incremental chunk-independent 128-bit prefix hash (8 B/step) for [`StreamOverflowSlot`].
#[derive(Clone, Copy)]
struct StreamPrefixHash { a: u64, b: u64, rem: [u8; 8], rem_len: u8 }

impl Default for StreamPrefixHash {
    fn default() -> Self { Self { a: 0x9e37_79b9_7f4a_7c15, b: 0xc2b2_ae3d_27d4_eb4f, rem: [0; 8], rem_len: 0 } }
}

impl StreamPrefixHash {
    fn mix(&mut self, w: u64) {
        self.a = (self.a.rotate_left(5) ^ w).wrapping_mul(0x517c_c1b7_2722_0a95);
        self.b = (self.b.rotate_right(11) ^ w.wrapping_mul(0x517c_c1b7_2722_0a95)).wrapping_mul(0x94d0_49bb_1331_11eb);
    }
    fn update(&mut self, mut bytes: &[u8]) {
        if self.rem_len > 0 {
            let have = self.rem_len as usize;
            let take = (8 - have).min(bytes.len());
            self.rem[have..have + take].copy_from_slice(&bytes[..take]);
            self.rem_len += take as u8;
            bytes = &bytes[take..];
            if self.rem_len == 8 { self.mix(u64::from_le_bytes(self.rem)); self.rem = [0; 8]; self.rem_len = 0; }
        }
        let (chunks, tail) = bytes.as_chunks::<8>();
        for &c in chunks { self.mix(u64::from_le_bytes(c)); }
        if !tail.is_empty() { self.rem[..tail.len()].copy_from_slice(tail); self.rem_len = tail.len() as u8; }
    }
    fn finish(&self) -> (u64, u64) {
        let mut h = *self;
        if h.rem_len > 0 { h.mix(u64::from_le_bytes(h.rem) ^ (h.rem_len as u64).rotate_left(32)); }
        let a = (h.a ^ (h.a >> 33)).wrapping_mul(0xff51_afd7_ed55_8ccd);
        let b = (h.b ^ (h.b >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        (a ^ (a >> 33), b ^ (b >> 27))
    }
    fn digest(bytes: &[u8]) -> (u64, u64) { let mut h = Self::default(); h.update(bytes); h.finish() }
}

#[derive(Clone, Copy, Default)]
struct StreamOverflowSlot {
    ctx: (u64, u32, u64),
    settled_nl_len: usize,
    last_len: usize,
    hash: StreamPrefixHash,
    head: [u8; OVERFLOW_SENTINEL_LEN],
    tail: [u8; OVERFLOW_SENTINEL_LEN],
    prefix_overflows: bool,
}

impl StreamOverflowSlot {
    fn matches(&self, code: &[u8], ctx: (u64, u32, u64)) -> bool {
        if self.ctx != ctx || code.len() < self.settled_nl_len { return false; }
        let prefix = &code[..self.settled_nl_len];
        let n = self.settled_nl_len.min(OVERFLOW_SENTINEL_LEN);
        prefix[..n] == self.head[..n]
            && prefix[self.settled_nl_len - n..] == self.tail[..n]
            && StreamPrefixHash::digest(prefix) == self.hash.finish()
    }
    fn extend_to(&mut self, code: &[u8], new_settled: usize, overflows: bool) {
        if new_settled > self.settled_nl_len {
            self.hash.update(&code[self.settled_nl_len..new_settled]);
            let n = new_settled.min(OVERFLOW_SENTINEL_LEN);
            if self.settled_nl_len < OVERFLOW_SENTINEL_LEN { self.head[..n].copy_from_slice(&code[..n]); }
            self.tail[..n].copy_from_slice(&code[new_settled - n..new_settled]);
            self.settled_nl_len = new_settled;
        }
        self.prefix_overflows |= overflows;
        self.last_len = code.len();
    }
}

#[derive(Default)]
struct StreamOverflowMemo { slots: [StreamOverflowSlot; STREAM_OVERFLOW_SLOTS], len: u8 }

impl StreamOverflowMemo {
    fn clear(&mut self) { self.len = 0; }
    fn find_and_promote(&mut self, code: &[u8], ctx: (u64, u32, u64)) -> Option<StreamOverflowSlot> {
        let n = self.len as usize;
        let idx = self.slots[..n].iter().enumerate()
            .filter(|(_, s)| s.matches(code, ctx))
            .max_by_key(|(_, s)| (s.prefix_overflows, s.settled_nl_len))
            .map(|(i, _)| i)?;
        if idx + 1 != n { self.slots[idx..n].rotate_left(1); }
        Some(self.slots[n - 1])
    }
    fn upsert(&mut self, slot: StreamOverflowSlot, replace_mru: bool) {
        let n = self.len as usize;
        if replace_mru && n > 0 { self.slots[n - 1] = slot; return; }
        if n < STREAM_OVERFLOW_SLOTS { self.slots[n] = slot; self.len += 1; } else {
            self.slots.rotate_left(1);
            self.slots[STREAM_OVERFLOW_SLOTS - 1] = slot;
        }
    }
}

#[derive(Default)]
struct CodeMetricCaches {
    ascii: HashMap<u64, AsciiMetrics, BuildHasherDefault<rune_motion::Fx>>,
    overflow: OverflowCache,
    stream_overflow: StreamOverflowMemo,
}

fn rest_code_caches(c: &mut CodeMetricCaches, _commit_gen: u64) {
    c.ascii.clear();
    if c.ascii.capacity() > 32 { c.ascii.shrink_to(0); }
    c.overflow.map.clear();
    c.overflow.order.clear();
    if c.overflow.map.capacity() > 32 { c.overflow.map.shrink_to(0); }
    if c.overflow.order.capacity() > 32 { c.overflow.order.shrink_to(0); }
    c.stream_overflow.clear();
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

/// Scans `slice` line by line, returning `(first_overflow_nl_end, overflows)` (`Some(nl_end)` is
/// the byte offset after the `\n` of the first overflowing complete line).
fn scan_overflow_slice(slice: &str, font: TextStyle, avail: f32, epoch: u64) -> (Option<usize>, bool) {
    let ascii = ascii_metrics_cached(font, epoch);
    let mono = matches!(font.family, Family::Mono | Family::SystemMono);
    let non_ascii_ub = ascii.map_or(font.size, |(_, widest, _)| widest.max(font.size)) * 2.5;
    let (bytes, mut off) = (slice.as_bytes(), 0usize);
    while off < bytes.len() {
        let rel_nl = bytes[off..].iter().position(|&b| b == b'\n');
        let line_end = rel_nl.map_or(bytes.len(), |r| off + r);
        let trimmed = slice[off..line_end].strip_suffix('\r').unwrap_or(&slice[off..line_end]);
        if trimmed.split('\r').any(|l| !l.is_empty() && line_overflows(l, font, avail, ascii.as_ref(), mono, non_ascii_ub)) {
            return (rel_nl.map(|_| line_end + 1), true);
        }
        if rel_nl.is_none() { break; }
        off = line_end + 1;
    }
    (None, false)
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
    if code.is_empty() { return false; }
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    // Match `rune::runtime::commit::device::border` + `pixel_snap::line_width` for `.border(0.5, ..)`.
    let border_side = (0.5 * s + 1.0 / 64.0).floor().max(1.0) / s;
    let avail = text_w - inset - 2.0 * pad_x - 2.0 * border_side;
    if avail <= 0.0 { return code.bytes().any(|b| b != b'\n' && b != b'\r'); }
    let ctx = (hash_of(font), avail.to_bits(), rune::text::font_epoch());
    let key_for = |d| OverflowKey { digest: d, len: code.len(), font: ctx.0, avail: ctx.1, epoch: ctx.2 };
    let make_key = || key_for(digest.unwrap_or_else(|| {
        let mut h = memo::PairHasher::new();
        code.hash(&mut h);
        h.finish128()
    }));
    let caches = code_caches_slot();
    let cached_hit = |k: &OverflowKey| caches.borrow().overflow.get(k);
    if let Some(d) = digest && let Some(v) = cached_hit(&key_for(d)) { return v; }
    let bytes = code.as_bytes();
    let matched = caches.borrow_mut().stream_overflow.find_and_promote(bytes, ctx);
    if let Some(mut slot) = matched {
        let growing = code.len() > slot.last_len;
        if slot.prefix_overflows {
            slot.last_len = code.len();
            let mut g = caches.borrow_mut();
            g.stream_overflow.upsert(slot, true);
            if !growing && let Some(d) = digest { g.overflow.insert(key_for(d), true); }
            return true;
        }
        if !growing && digest.is_none() && let Some(v) = cached_hit(&make_key()) { return v; }
        let delta = &code[slot.settled_nl_len..];
        let (hit_nl, overflows) = scan_overflow_slice(delta, font, avail, ctx.2);
        let rel = hit_nl.unwrap_or_else(|| delta.rfind('\n').map_or(0, |i| i + 1));
        slot.extend_to(bytes, slot.settled_nl_len + rel, hit_nl.is_some());
        let mut g = caches.borrow_mut();
        g.stream_overflow.upsert(slot, true);
        if !growing { g.overflow.insert(make_key(), overflows); }
        return overflows;
    }
    let key = make_key();
    if digest.is_none() && let Some(v) = cached_hit(&key) { return v; }
    let (hit_nl, overflows) = scan_overflow_slice(code, font, avail, ctx.2);
    let settled_nl = hit_nl.unwrap_or_else(|| code.rfind('\n').map_or(0, |i| i + 1));
    let mut g = caches.borrow_mut();
    if settled_nl > 0 {
        let mut slot = StreamOverflowSlot { ctx, ..StreamOverflowSlot::default() };
        slot.extend_to(bytes, settled_nl, hit_nl.is_some());
        g.stream_overflow.upsert(slot, false);
    }
    g.overflow.insert(key, overflows);
    overflows
}

#[cfg(test)]
fn test_overflow_cache_counts() -> (usize, usize) {
    let c = code_caches_slot();
    let g = c.borrow();
    (g.overflow.map.len(), g.stream_overflow.len as usize)
}
#[cfg(test)]
fn test_rest_code_caches() { rest_code_caches(&mut code_caches_slot().borrow_mut(), 0); }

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
        El::rich_certified(shown, spans).text_highlights(highlights),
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
        let body = if shell.is_some() {
            tabbed(code, rune::text::CertifiedSpans::new(), highlights, s.code_block)
        } else if !needs_tab_pad && !s.syntax.has_weights() {
            match self.color_syntax_spans(code, source) {
                Some(cspans) if !cspans.is_empty() => rich(code, Vec::new()).color_spans_shared(cspans),
                _ => rich(code, Vec::new()),
            }
            .text_highlights(highlights)
        } else if !needs_tab_pad && let Some(shared) = self.shared_syntax_spans(code, source) {
            match shared {
                rune::SharedSpans::Empty => rich(code, Vec::new()),
                rune::SharedSpans::Shared(rc) => El::rich_shared(code, rc),
                other => rich(code, other.into_vec()),
            }
            .text_highlights(highlights)
        } else {
            let spans = self.certified_syntax_spans(code, source);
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

    /// Compact 24-byte paint-only [`ColorSpan`](rune::ColorSpan)s for `code` whenever
    /// `!self.s.syntax.has_weights()`, avoiding 92-byte [`Span`] allocation while reusing the
    /// streaming lexer's settled frontier on open fences.
    pub(in crate::markdown) fn color_syntax_spans(
        &self,
        code: &str,
        source: Option<&Source>,
    ) -> Option<std::rc::Rc<[rune::ColorSpan]>> {
        if self.s.syntax.has_weights() {
            return None;
        }
        let src = source.filter(|_| self.s.highlight)?;
        let lang = src.lang.as_deref();
        #[cfg(feature = "syntax")]
        if self.highlighter.is_builtin() && !lang.is_some_and(crate::syntax::known) {
            return Some(std::rc::Rc::from([]));
        }
        #[cfg(not(feature = "syntax"))]
        if self.highlighter.is_builtin() {
            return Some(std::rc::Rc::from([]));
        }
        let prefix = code.get(..src.coloured)?;
        if prefix.is_empty() {
            return Some(std::rc::Rc::from([]));
        }
        if self.streaming && src.open {
            self.highlighter.color_spans_streaming(lang, prefix, &self.s.syntax, 0)
        } else {
            self.highlighter.shared_color_spans(lang, prefix, &self.s.syntax, 0)
        }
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
#[path = "code_tests.rs"]
mod tests;
