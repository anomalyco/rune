//! Measure unwrapped code lines and reuse overflow results as a fence streams in.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasherDefault, Hash};
use std::rc::Rc;

use rune::{Family, TextStyle};

use crate::markdown::{Dialect, memo, render::hash_of};

/// Exact append-only stream epoch identity when `StreamSourceKey::len` matched the presented
/// source slice with no active `InputTransform`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::markdown) struct VerifiedStream {
    pub(in crate::markdown) source_id: u64,
    pub(in crate::markdown) epoch: u64,
    pub(in crate::markdown) dialect: Dialect,
    pub(in crate::markdown) streaming: bool,
}

impl VerifiedStream {
    /// Binds this stream epoch to a top-level code block whose rendered bytes map 1:1 contiguously
    /// from `src[src_start..src_start + code.len()]`.
    #[inline]
    pub(in crate::markdown) const fn at(self, src_start: u32) -> VerifiedCodeStream {
        VerifiedCodeStream { stream: self, src_start }
    }
}

/// Exact identity of one contiguous top-level code block inside a [`VerifiedStream`].
///
/// Keying on the block's source byte start rather than its document fence ordinal prevents stale
/// overflow hits when an append removes an earlier block (for example a trailing `$$` display
/// equation turning into prose once a character follows it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::markdown) struct VerifiedCodeStream {
    stream: VerifiedStream,
    src_start: u32,
}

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

#[cfg(test)]
thread_local! {
    static STREAM_PREFIX_HASH_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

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
    fn digest(bytes: &[u8]) -> (u64, u64) {
        #[cfg(test)]
        STREAM_PREFIX_HASH_CALLS.set(STREAM_PREFIX_HASH_CALLS.get() + 1);
        let mut h = Self::default();
        h.update(bytes);
        h.finish()
    }
}

#[derive(Clone, Copy, Default)]
struct StreamOverflowSlot {
    ctx: (u64, u32, u64),
    stream: Option<VerifiedCodeStream>,
    settled_nl_len: usize,
    last_len: usize,
    hash: StreamPrefixHash,
    head: [u8; OVERFLOW_SENTINEL_LEN],
    tail: [u8; OVERFLOW_SENTINEL_LEN],
    prefix_overflows: bool,
}

impl StreamOverflowSlot {
    fn sentinels_match(&self, code: &[u8], ctx: (u64, u32, u64)) -> bool {
        if self.ctx != ctx || code.len() < self.settled_nl_len { return false; }
        let prefix = &code[..self.settled_nl_len];
        let n = self.settled_nl_len.min(OVERFLOW_SENTINEL_LEN);
        prefix[..n] == self.head[..n] && prefix[self.settled_nl_len - n..] == self.tail[..n]
    }
    fn matches_verified(&self, code: &[u8], ctx: (u64, u32, u64), key: VerifiedCodeStream) -> bool {
        self.stream == Some(key) && code.len() >= self.last_len && self.sentinels_match(code, ctx)
    }
    fn matches(&self, code: &[u8], ctx: (u64, u32, u64)) -> bool {
        self.sentinels_match(code, ctx)
            && StreamPrefixHash::digest(&code[..self.settled_nl_len]) == self.hash.finish()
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
    fn find_and_promote(&mut self, code: &[u8], ctx: (u64, u32, u64), stream: Option<VerifiedCodeStream>) -> Option<StreamOverflowSlot> {
        let n = self.len as usize;
        let idx = stream
            .and_then(|key| {
                self.slots[..n].iter().enumerate()
                    .filter(|(_, s)| s.matches_verified(code, ctx, key))
                    .max_by_key(|(_, s)| (s.prefix_overflows, s.settled_nl_len))
                    .map(|(i, _)| i)
            })
            .or_else(|| {
                self.slots[..n].iter().enumerate()
                    .filter(|(_, s)| s.matches(code, ctx))
                    .max_by_key(|(_, s)| (s.prefix_overflows, s.settled_nl_len))
                    .map(|(i, _)| i)
            })?;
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

/// Returns `post` when `font_epoch()` stayed unchanged or completed cold global initialization
/// (`0 -> 1` in `measure_scope::ensure_fonts` before first shaping); returns `None` otherwise so
/// caches never store metrics computed across a mid-pass font change.
#[inline]
fn settled_font_epoch(pre: u64, post: u64) -> Option<u64> {
    (post == pre || (pre == 0 && post == 1)).then_some(post)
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
    let Some(store_epoch) = settled_font_epoch(epoch, rune::text::font_epoch()) else {
        return m;
    };
    let store_key = if store_epoch == epoch { key } else { hash_of((font, store_epoch)) };
    let mut guard = slot.borrow_mut();
    if guard.ascii.len() >= 64 {
        guard.ascii.clear();
    }
    guard.ascii.insert(store_key, m);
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
#[allow(clippy::too_many_arguments)]
pub(in crate::markdown) fn code_overflows_at(
    code: &str,
    digest: Option<(u64, u64)>,
    stream: Option<VerifiedCodeStream>,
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
    let matched = caches.borrow_mut().stream_overflow.find_and_promote(bytes, ctx, stream);
    if let Some(mut slot) = matched {
        slot.stream = stream;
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
        if rune::text::font_epoch() == ctx.2 {
            let rel = hit_nl.unwrap_or_else(|| delta.rfind('\n').map_or(0, |i| i + 1));
            slot.extend_to(bytes, slot.settled_nl_len + rel, hit_nl.is_some());
            let mut g = caches.borrow_mut();
            g.stream_overflow.upsert(slot, true);
            if !growing { g.overflow.insert(make_key(), overflows); }
        }
        return overflows;
    }
    let key = make_key();
    if digest.is_none() && let Some(v) = cached_hit(&key) { return v; }
    let (hit_nl, overflows) = scan_overflow_slice(code, font, avail, ctx.2);
    let Some(store_epoch) = settled_font_epoch(ctx.2, rune::text::font_epoch()) else {
        return overflows;
    };
    let settled_nl = hit_nl.unwrap_or_else(|| code.rfind('\n').map_or(0, |i| i + 1));
    let mut g = caches.borrow_mut();
    if settled_nl > 0 {
        let mut slot = StreamOverflowSlot {
            ctx: (ctx.0, ctx.1, store_epoch),
            stream,
            ..StreamOverflowSlot::default()
        };
        slot.extend_to(bytes, settled_nl, hit_nl.is_some());
        g.stream_overflow.upsert(slot, false);
    }
    g.overflow.insert(OverflowKey { epoch: store_epoch, ..key }, overflows);
    overflows
}

#[cfg(test)]
pub(super) fn test_overflow_cache_counts() -> (usize, usize) {
    let c = code_caches_slot();
    let g = c.borrow();
    (g.overflow.map.len(), g.stream_overflow.len as usize)
}
#[cfg(test)]
pub(super) fn test_rest_code_caches() { rest_code_caches(&mut code_caches_slot().borrow_mut(), 0); }

#[cfg(test)]
mod tests {
    use super::*;

    fn stream_key(source_id: u64, epoch: u64, src_start: u32) -> VerifiedCodeStream {
        VerifiedStream { source_id, epoch, dialect: Dialect::default(), streaming: true }.at(src_start)
    }

    #[test]
    fn verified_stream_append_skips_prefix_rehash_and_unverified_rechecks() {
        test_rest_code_caches();
        let font = TextStyle::new(13.0, 400.0).mono();
        let (width, inset, pad_x, scale) = (Some(260.0), 0.0, 12.0, 1.0);
        let head = "let head_mark = 1;\n";
        let tail = "let tail_mark = 3;\n";
        let mid_short = "0123456789\n".repeat(10);
        let mid_wide = format!("{}\n", "a".repeat(109));
        assert_eq!(mid_short.len(), mid_wide.len());

        let k_e1 = stream_key(10, 1, 8);
        let s1 = format!("{head}{mid_short}{tail}");
        let s2 = format!("{head}{mid_short}{tail}let d = 4;\n");
        let s3 = format!("{head}{mid_short}{tail}let d = 4;\nlet e = 5;");
        assert!(!code_overflows_at(&s1, None, Some(k_e1), font, width, inset, pad_x, scale));
        STREAM_PREFIX_HASH_CALLS.set(0);
        assert!(!code_overflows_at(&s2, None, Some(k_e1), font, width, inset, pad_x, scale));
        assert!(!code_overflows_at(&s3, None, Some(k_e1), font, width, inset, pad_x, scale));
        assert_eq!(STREAM_PREFIX_HASH_CALLS.get(), 0, "verified appends must skip full-prefix rehash");

        // Different `src_start` on the same `(source_id, epoch)` must re-verify even when
        // sentinels and length match.
        let edited = format!("{head}{mid_wide}{tail}let d = 4;\nlet e = 5;\n");
        STREAM_PREFIX_HASH_CALLS.set(0);
        assert!(code_overflows_at(&edited, None, Some(stream_key(10, 1, 200)), font, width, inset, pad_x, scale));
        assert!(STREAM_PREFIX_HASH_CALLS.get() > 0, "shifted src_start must re-verify prefix hash");

        // Epoch bump after a same-length mid-prefix rewrite also re-verifies and detects overflow.
        test_rest_code_caches();
        assert!(!code_overflows_at(&s2, None, Some(k_e1), font, width, inset, pad_x, scale));
        STREAM_PREFIX_HASH_CALLS.set(0);
        assert!(code_overflows_at(&edited, None, Some(stream_key(10, 2, 8)), font, width, inset, pad_x, scale));
        assert!(STREAM_PREFIX_HASH_CALLS.get() > 0, "epoch bump must re-verify prefix hash");

        // An unkeyed extension clears the slot's verified tag so a later call with the old stream
        // key cannot skip verification over the unkeyed suffix.
        test_rest_code_caches();
        let k2 = stream_key(20, 1, 8);
        let base = format!("{head}let b = 2;\n{tail}");
        assert!(!code_overflows_at(&base, None, Some(k2), font, width, inset, pad_x, scale));
        let unkeyed = format!("{base}{mid_short}{tail}");
        STREAM_PREFIX_HASH_CALLS.set(0);
        assert!(!code_overflows_at(&unkeyed, None, None, font, width, inset, pad_x, scale));
        assert!(STREAM_PREFIX_HASH_CALLS.get() > 0, "unkeyed match must verify prefix hash");
        let mutated = format!("{base}{mid_wide}{tail}let z = 0;\n");
        STREAM_PREFIX_HASH_CALLS.set(0);
        assert!(code_overflows_at(&mutated, None, Some(k2), font, width, inset, pad_x, scale));
        assert!(STREAM_PREFIX_HASH_CALLS.get() > 0, "old stream key must re-verify after unkeyed update");
        test_rest_code_caches();
    }

    #[test]
    fn display_math_eof_ordinal_shift_does_not_reuse_overflow_slot() {
        use crate::markdown::{Markdown, MarkdownStyle, StreamSourceKey};

        test_rest_code_caches();
        let style = MarkdownStyle::neutral(true).text_width(260.0);
        let head = "let head_mark = 1;\n";
        let tail = "let tail_mark = 3;\n";
        let mid_short = "0123456789\n".repeat(10);
        let mid_wide = format!("{}\n", "a".repeat(109));
        assert_eq!(mid_short.len(), mid_wide.len());

        let measure = |src: &str, key: StreamSourceKey| -> Vec<(usize, bool)> {
            let seen = Rc::new(RefCell::new(Vec::new()));
            let seen_cl = Rc::clone(&seen);
            let _ = Markdown::for_stream(key)
                .scroll_wide(true)
                .code_frame(move |card, f| {
                    seen_cl.borrow_mut().push((f.index, f.overflows()));
                    card
                })
                .render_str(&style, src);
            seen.take()
        };

        // Trailing `$$` display equation at EOF takes fence ordinal 0 and does not overflow.
        let sid = 0x5EED_0F10_u64;
        let s1 = format!("$$\n{head}{mid_short}{tail}let z = 0;\n$$");
        assert_eq!(measure(&s1, StreamSourceKey::new(sid, 1, s1.len())), vec![(0, false)]);

        // Appending `x` turns the `$$` block into prose so the following fence inherits ordinal 0
        // with identical head/tail sentinels and byte length, yet wider middle content.
        let s2 = format!("{s1}x\n\n```rust\n{head}{mid_wide}{tail}let z = 0;\n");
        STREAM_PREFIX_HASH_CALLS.set(0);
        assert_eq!(
            measure(&s2, StreamSourceKey::new(sid, 1, s2.len())),
            vec![(0, true)],
            "fence inheriting ordinal 0 must detect overflow",
        );
        assert!(STREAM_PREFIX_HASH_CALLS.get() > 0, "ordinal shift must verify prefix hash");

        // Contiguous top-level fenced code appends still skip full-prefix re-hashing.
        test_rest_code_caches();
        let f1 = format!("```rust\n{head}{mid_short}{tail}let d = 4;\n");
        let f2 = format!("{f1}let e = 5;\n");
        let f3 = format!("{f2}let g = 6;");
        assert_eq!(measure(&f1, StreamSourceKey::new(sid, 2, f1.len())), vec![(0, false)]);
        STREAM_PREFIX_HASH_CALLS.set(0);
        assert_eq!(measure(&f2, StreamSourceKey::new(sid, 2, f2.len())), vec![(0, false)]);
        assert_eq!(measure(&f3, StreamSourceKey::new(sid, 2, f3.len())), vec![(0, false)]);
        assert_eq!(STREAM_PREFIX_HASH_CALLS.get(), 0, "contiguous top-level appends must skip full-prefix rehash");
        test_rest_code_caches();
    }

    #[test]
    fn normalized_or_tab_expanded_fences_are_not_marked_verbatim() {
        let (_, plain_src, _, _, _, _) =
            crate::markdown::parser::parse_doc_with("```rust\nabc\nz\n```\n", Dialect::default());
        assert!(plain_src[0].verbatim);

        // Tab expansion (+1) + CRLF normalization (-1) cancel in length, so `verbatim` must be false.
        let (_, tab_crlf, _, _, _, _) =
            crate::markdown::parser::parse_doc_with("   ~~~\n\tabc\r\nz\n", Dialect::default());
        assert!(!tab_crlf[0].verbatim);

        // Bare CR and NUL replacement rewrite bytes, so `verbatim` must be false.
        let (_, bare_cr, _, _, _, _) =
            crate::markdown::parser::parse_doc_with("```\nabc\rz\n", Dialect::default());
        assert!(!bare_cr[0].verbatim);

        let (_, with_nul, _, _, _, _) =
            crate::markdown::parser::parse_doc_with("```\nab\0c\nz\n", Dialect::default());
        assert!(!with_nul[0].verbatim);

        // Display math synthesizes line breaks rather than slicing verbatim `Event::Text`.
        let (_, math_src, _, _, _, _) =
            crate::markdown::parser::parse_doc_with("$$\na\nb\n$$\n", Dialect::default());
        assert!(!math_src[0].verbatim);
    }
}
