//! Shortcut-only inline code spans (`` `⌘⇧K` ``, `` `⌥⌘K` ``, `` `⌘⏎` ``, `` `Esc` ``,
//! `` `Ctrl+Shift+P` ``) rendered as Compact Square inline keycaps while preserving the original
//! authored shortcut text for selection, copy, search, and accessibility.

mod parse;
pub(in crate::markdown) use parse::parse_shortcut_strokes;
use parse::{MAX_TOTAL_CAPS, ParsedStrokes, parse_shortcut_inline};

use rune::{InlineAlign, InlineBox, OpticalSize, Shadow};
use rune_core::rest_hooks::{register_thread_rest_hook, register_thread_trim_hook};
use rune_core::tls::thread_local;

use super::*;

const HORIZONTAL_PULL: f32 = 0.3;
/// Zero-advance non-breaking placeholder replacing concealed shortcut bytes so `CaseSource` keeps
/// a non-empty atomic span for Find highlight reads and partial drag selections across the box.
const PLACEHOLDER: &str = "\u{2060}";

/// Maximum keycap metric entries retained in steady state (bounded linear-scan LRU, immune to
/// hash-flooding DoS).
const MAX_RETAINED_CAP: usize = 64;
/// Maximum keycap metric entries retained after an active thread trim hook fires.
const ACTIVE_TRIM_CAP: usize = 16;
/// Maximum UTF-8 byte length of a cached keycap label (every normalized label is `<= 12` bytes).
const MAX_CACHED_LABEL_BYTES: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FontKey {
    family: Family,
    size_bits: u32,
    weight_bits: u32,
    line_height_bits: u32,
    tracking_bits: u32,
    variations: &'static str,
    features: &'static str,
    optical_size_tag: u8,
    optical_size_bits: u32,
    italic: bool,
}

impl FontKey {
    #[inline]
    fn from_style(style: TextStyle) -> Self {
        let TextStyle { size, weight, family, line_height, tracking, variations, features, optical_size, italic } =
            style;
        let (optical_size_tag, optical_size_bits) = match optical_size {
            OpticalSize::Auto => (0, 0),
            OpticalSize::FontDefault => (1, 0),
            OpticalSize::Fixed(fixed) => (2, fixed.to_bits()),
        };
        Self {
            family,
            size_bits: size.to_bits(),
            weight_bits: weight.to_bits(),
            line_height_bits: line_height.to_bits(),
            tracking_bits: tracking.to_bits(),
            variations,
            features,
            optical_size_tag,
            optical_size_bits,
            italic,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MetricKey {
    label_len: u8,
    is_offset: bool,
    label: [u8; MAX_CACHED_LABEL_BYTES],
    font: FontKey,
}

impl MetricKey {
    #[inline]
    fn new(label: &str, style: TextStyle, is_offset: bool) -> Option<Self> {
        let bytes = label.as_bytes();
        if bytes.len() > MAX_CACHED_LABEL_BYTES {
            return None;
        }
        let mut buf = [0u8; MAX_CACHED_LABEL_BYTES];
        buf[..bytes.len()].copy_from_slice(bytes);
        Some(Self {
            label_len: bytes.len() as u8,
            is_offset,
            label: buf,
            font: FontKey::from_style(style),
        })
    }
}

#[derive(Clone, Copy)]
struct MetricEntry {
    key: MetricKey,
    value: (f32, f32),
}

/// Bounded flat MRU-ordered cache for short keycap widths (`is_offset = false`, `.0`) and
/// single-glyph optical offsets (`is_offset = true`, `(dx, dy)`), scoped to one [`crate::MetricsKey`].
#[derive(Default)]
struct KeycapMetricsCache {
    metrics: crate::MetricsKey,
    entries: Vec<MetricEntry>,
}

impl KeycapMetricsCache {
    fn get(&mut self, metrics: crate::MetricsKey, key: MetricKey) -> Option<(f32, f32)> {
        if self.metrics != metrics {
            return None;
        }
        let idx = self.entries.iter().position(|entry| entry.key == key)?;
        if idx > 0 {
            self.entries[..=idx].rotate_right(1);
        }
        Some(self.entries[0].value)
    }

    fn insert(&mut self, metrics: crate::MetricsKey, key: MetricKey, value: (f32, f32)) {
        if self.metrics != metrics {
            self.entries.clear();
            self.metrics = metrics;
        }
        if let Some(idx) = self.entries.iter().position(|entry| entry.key == key) {
            self.entries[idx].value = value;
            if idx > 0 {
                self.entries[..=idx].rotate_right(1);
            }
            return;
        }
        if self.entries.len() >= MAX_RETAINED_CAP {
            self.entries.truncate(MAX_RETAINED_CAP - 1);
        }
        self.entries.push(MetricEntry { key, value });
        if self.entries.len() > 1 {
            self.entries.rotate_right(1);
        }
    }
}

thread_local! {
    static KEYCAP_CACHE: RefCell<Option<KeycapMetricsCache>> = const { RefCell::new(None) };
    static KEYCAP_REST_EPOCH: Cell<u64> = const { Cell::new(0) };
    static KEYCAP_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

#[inline]
fn cap_entries(entries: &mut Vec<MetricEntry>, max_cap: usize) -> bool {
    if entries.len() > max_cap {
        entries.truncate(max_cap);
    }
    if entries.capacity() > max_cap {
        entries.shrink_to(max_cap);
        if entries.capacity() > max_cap {
            *entries = Vec::new();
        }
    }
    entries.capacity() > 0
}

#[inline]
fn take_keycap_cache() -> Option<KeycapMetricsCache> {
    KEYCAP_CACHE
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten()
}

#[inline]
fn bump_keycap_rest_epoch() -> Option<u64> {
    KEYCAP_REST_EPOCH
        .try_with(|epoch| {
            let next = epoch.get().wrapping_add(1);
            epoch.set(next);
            next
        })
        .ok()
}

fn park_keycap_cache(cache: KeycapMetricsCache, expected_epoch: u64) {
    let stale = expected_epoch.wrapping_add(1);
    let mut incoming = Some(cache);
    KEYCAP_CACHE
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut()
                && slot.is_none()
                && KEYCAP_REST_EPOCH.try_with(Cell::get).unwrap_or(stale) == expected_epoch
            {
                *slot = incoming.take();
            }
        })
        .ok();
    // Drop any rejected cache strictly outside `try_with` / `try_borrow_mut`.
    drop(incoming);
}

fn trim_keycap_cache() {
    let epoch = bump_keycap_rest_epoch();
    let Some(mut cache) = take_keycap_cache() else { return };
    let Some(epoch) = epoch else {
        drop(cache);
        return;
    };
    if cap_entries(&mut cache.entries, ACTIVE_TRIM_CAP) {
        park_keycap_cache(cache, epoch);
    }
}

fn release_keycap_cache() {
    bump_keycap_rest_epoch();
    let evicted = take_keycap_cache();
    drop(evicted);
}

#[cold]
#[inline(never)]
fn register_keycap_hooks() {
    register_thread_trim_hook(trim_keycap_cache);
    register_thread_rest_hook(release_keycap_cache);
}

struct KeycapCacheGuard {
    cache: KeycapMetricsCache,
    rest_epoch: Option<u64>,
}

impl Drop for KeycapCacheGuard {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        let Some(expected_epoch) = self.rest_epoch else {
            return;
        };
        let stale = expected_epoch.wrapping_add(1);
        if KEYCAP_REST_EPOCH.try_with(Cell::get).unwrap_or(stale) != expected_epoch {
            return;
        }
        let mut cache = std::mem::take(&mut self.cache);
        if cap_entries(&mut cache.entries, MAX_RETAINED_CAP) {
            park_keycap_cache(cache, expected_epoch);
        }
    }
}

/// Checks out this thread's [`KeycapMetricsCache`], falling back to a fresh empty cache on
/// re-entrancy, borrow contention, or TLS teardown.
fn checkout_keycap_cache() -> KeycapCacheGuard {
    if !KEYCAP_HOOKS_REGISTERED.try_with(|flag| flag.replace(true)).unwrap_or(true) {
        register_keycap_hooks();
    }
    let rest_epoch = KEYCAP_REST_EPOCH.try_with(Cell::get).ok();
    let cache =
        if rest_epoch.is_some() { take_keycap_cache().unwrap_or_default() } else { KeycapMetricsCache::default() };
    KeycapCacheGuard { cache, rest_epoch }
}

#[inline]
fn with_keycap_cache<R>(f: impl FnOnce(&mut KeycapMetricsCache) -> R) -> R {
    let mut guard = checkout_keycap_cache();
    f(&mut guard.cache)
}

fn cached_cap_metric(
    label: &str,
    style: TextStyle,
    is_offset: bool,
    compute: impl FnOnce() -> (f32, f32),
) -> (f32, f32) {
    let Some(key) = MetricKey::new(label, style, is_offset) else {
        return compute();
    };
    let pre_epoch = rune::text::font_epoch();
    let pre_metrics = crate::metrics_key();
    if let Some(mk) = pre_metrics
        && let Some(hit) = with_keycap_cache(|cache| cache.get(mk, key))
    {
        return hit;
    }
    let val = compute();
    if let Some(mk) = pre_metrics.filter(|&mk| crate::settled_metrics_key(pre_epoch) == Some(mk)) {
        with_keycap_cache(|cache| cache.insert(mk, key, val));
    }
    val
}

pub(in crate::markdown) struct ShortcutHit {
    pub(in crate::markdown) code_range: Range<usize>,
    pub(in crate::markdown) lead_pad: Option<Range<usize>>,
    pub(in crate::markdown) trail_pad: Option<Range<usize>>,
    /// Keycap labels grouped by chord stroke (`⌘K ⌘S` -> `[["⌘", "K"], ["⌘", "S"]]`).
    strokes: ParsedStrokes,
}

impl ShortcutHit {
    pub(in crate::markdown) fn full_range(&self) -> Range<usize> {
        let start = self.lead_pad.as_ref().map_or(self.code_range.start, |r| r.start);
        let end = self.trail_pad.as_ref().map_or(self.code_range.end, |r| r.end);
        start..end
    }

    pub(in crate::markdown) fn matches_pad(&self, range: Range<usize>) -> bool {
        self.lead_pad.as_ref() == Some(&range) || self.trail_pad.as_ref() == Some(&range)
    }
}

#[derive(Clone, Copy)]
struct CapGeom {
    side: f32,
    pad_x: f32,
    radius: f32,
    gap: f32,
    stroke_gap: f32,
    outer_pad: f32,
    font: TextStyle,
}

fn cap_geom(s: &MarkdownStyle, text_font: TextStyle) -> CapGeom {
    let ratio = (text_font.size / 14.0).clamp(0.75, 2.0);
    let side = (17.0 * ratio).round().max(12.0);
    let pad_x = (4.5 * ratio * 2.0).round() * 0.5;
    let radius = (4.0 * ratio * 2.0).round() * 0.5;
    let gap = (2.5 * ratio * 2.0).round() * 0.5;
    let stroke_gap = (7.0 * ratio * 2.0).round() * 0.5;
    let outer_pad = 1.0;
    let label_size = (10.5 * ratio * 4.0).round() * 0.25;
    let font = TextStyle {
        family: s.body.family,
        ..TextStyle::new(label_size, 530.0)
            .lh(label_size)
            .tracking(0.05 * ratio)
            .features("\"tnum\", \"lnum\"")
    };
    CapGeom { side, pad_x, radius, gap, stroke_gap, outer_pad, font }
}

fn cap_width(label: &str, g: CapGeom) -> f32 {
    if label.len() <= 1 {
        return g.side;
    }
    let mut chars = label.chars();
    if chars.next().is_none() || chars.next().is_none() {
        return g.side;
    }
    let text_w = cached_cap_metric(label, g.font, false, || {
        let w = rune::text::measure(label, &[], g.font, None).0;
        (if w.is_finite() { w.max(0.0) } else { 0.0 }, 0.0)
    })
    .0;
    (((text_w + 2.0 * g.pad_x) * 2.0).ceil() * 0.5).max(g.side)
}

fn fill_chord_widths(strokes: &ParsedStrokes, g: CapGeom, widths: &mut [f32; MAX_TOTAL_CAPS]) -> f32 {
    let count = strokes.stroke_count();
    if count == 0 {
        return 0.0;
    }
    let mut flat = 0usize;
    let mut strokes_w = 0.0f32;
    for stroke in strokes.iter() {
        if stroke.is_empty() {
            continue;
        }
        let mut caps_w = 0.0f32;
        for cap in stroke {
            let w = cap_width(cap.as_str(), g);
            widths[flat] = w;
            flat += 1;
            caps_w += w;
        }
        strokes_w += caps_w + g.gap * (stroke.len() - 1) as f32;
    }
    strokes_w + g.stroke_gap * (count - 1) as f32 + 2.0 * g.outer_pad
}

fn compute_optical_offset(label: &str, style: TextStyle) -> (f32, f32) {
    let ratio = style.size / 11.0;
    let Some(ink) = rune::text::ink(label, style) else {
        return fallback_offset(label, ratio);
    };
    let (w, h) = rune::text::measure(label, &[], style, None);
    let [cx, cy] = ink.centre();
    let x = match label {
        "↑" | "↓" => cx,
        _ => ink.optical(HORIZONTAL_PULL)[0],
    };
    let dx = w * 0.5 - x;
    let raw_dy = h * 0.5 - cy;
    let dy = match label {
        "," | "." | ";" => raw_dy.clamp(-1.25 * ratio, 0.0),
        "'" | "\"" => raw_dy.clamp(0.0, 1.75 * ratio),
        _ => raw_dy,
    };
    (dx, dy)
}

fn optical_offset(label: &str, style: TextStyle) -> (f32, f32) {
    let mut chars = label.chars();
    if !matches!((chars.next(), chars.next()), (Some(c), None) if !c.is_whitespace()) {
        return (0.0, 0.0);
    }
    cached_cap_metric(label, style, true, || compute_optical_offset(label, style))
}

fn fallback_offset(label: &str, ratio: f32) -> (f32, f32) {
    let dy = match label {
        "`" => 3.5,
        "⌃" | "^" => 2.0,
        "'" | "\"" => 1.75,
        "⏎" | "↵" | "⇧" => 0.5,
        "←" | "→" | "[" | "]" | "/" | "\\" | "-" => -0.5,
        "+" | "=" => -0.75,
        "~" | ":" => -1.0,
        "," | "." | ";" => -1.25,
        _ => 0.0,
    };
    (0.0, dy * ratio)
}

fn push_pad_conceal(text: &str, pad_range: &Option<Range<usize>>, out: &mut Vec<Range<usize>>) {
    let Some(r) = pad_range else { return };
    if let Some(slice) = text.get(r.clone())
        && let Some(rel) = slice.find(PAD)
    {
        out.push(r.start + rel..r.start + rel + PAD.len());
    }
}

fn pick_highlight<'a>(highlights: &'a [(TextHighlight, u8)], range: &Range<usize>) -> Option<&'a TextHighlight> {
    let mut best: Option<(&'a TextHighlight, u8)> = None;
    for (th, rank) in highlights {
        if (th.start as usize) < range.end && range.start < (th.end as usize)
            && best.is_none_or(|(_, br)| *rank >= br)
        {
            best = Some((th, *rank));
        }
    }
    best.map(|(th, _)| th)
}

fn row_with_indexed_key(prefix: &[u8], idx: usize) -> El {
    let mut buf = [0u8; 24];
    let plen = prefix.len().min(4);
    buf[..plen].copy_from_slice(&prefix[..plen]);
    let mut digits = [0u8; 20];
    let mut dlen = 0usize;
    let mut n = idx;
    loop {
        digits[dlen] = b'0' + (n % 10) as u8;
        dlen += 1;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    let mut pos = plen;
    for &d in digits[..dlen].iter().rev() {
        buf[pos] = d;
        pos += 1;
    }
    row().key(std::str::from_utf8(&buf[..pos]).unwrap_or(""))
}

fn build_cap_el(
    cap: &str,
    flat_idx: usize,
    w: f32,
    g: CapGeom,
    fill: Color,
    ink: Color,
    hl_ring: Option<(Color, f32)>,
    border: Option<Color>,
    struck: bool,
) -> El {
    let (dx, dy) = optical_offset(cap, g.font);
    const CAP_KEYS: [&str; 8] = ["k0", "k1", "k2", "k3", "k4", "k5", "k6", "k7"];
    let cap_row = if let Some(&k) = CAP_KEYS.get(flat_idx) {
        row().key(k)
    } else {
        row_with_indexed_key(b"k", flat_idx)
    };
    let mut cap_el = cap_row
        .w(w)
        .h(g.side)
        .center()
        .radius(g.radius)
        .fill(fill);
    if let Some((rc, rw)) = hl_ring {
        cap_el = cap_el.box_shadow(Shadow {
            spread: rw.max(0.5),
            color: rc,
            inset: true,
            ..Shadow::default()
        });
    } else if let Some(bc) = border {
        cap_el = cap_el.box_shadow(Shadow {
            spread: 0.5,
            color: bc,
            inset: true,
            ..Shadow::default()
        });
    }
    let mut label = text(cap).font(g.font).color(ink).offset(dx, dy);
    if struck {
        label = label.strike(0, cap.len(), None);
    }
    cap_el.child(label)
}

struct CodePadIndex {
    by_end: Vec<(u32, u32, usize)>,
    by_start: Vec<(u32, u32, usize)>,
}

impl CodePadIndex {
    fn build(spans: &[(u32, u32, Style)]) -> Self {
        let (mut by_end, mut by_start) = (Vec::<(u32, u32, usize)>::new(), Vec::<(u32, u32, usize)>::new());
        let (mut end_sorted, mut start_sorted) = (true, true);
        for (i, &(a, b, st)) in spans.iter().enumerate() {
            if st != Style::CodePad { continue; }
            if end_sorted && by_end.last().is_some_and(|&(pb, _, _)| b < pb) { end_sorted = false; }
            if start_sorted && by_start.last().is_some_and(|&(pa, _, _)| a < pa) { start_sorted = false; }
            by_end.push((b, a, i));
            by_start.push((a, b, i));
        }
        if !end_sorted { rune_core::sort::small_sort_unstable_by(&mut by_end, |a, b| (a.0, a.2) < (b.0, b.2)); }
        if !start_sorted { rune_core::sort::small_sort_unstable_by(&mut by_start, |a, b| (a.0, a.2) < (b.0, b.2)); }
        Self { by_end, by_start }
    }
}

fn first_pad_match(entries: &[(u32, u32, usize)], key: u32) -> Option<u32> {
    let i = entries.partition_point(|&(k, _, _)| k < key);
    entries.get(i).filter(|&&(k, _, _)| k == key).map(|&(_, other, _)| other)
}

impl Renderer<'_> {
    /// Unlinked, closed shortcut-only `Style::Code` spans in `resolved` when
    /// [`MarkdownStyle::shortcut_keycaps`] is enabled.
    pub(in crate::markdown) fn shortcut_hits(&self, resolved: &Inline) -> Vec<ShortcutHit> {
        let spans = resolved.spans.as_slice();
        if !self.s.shortcut_keycaps { return Vec::new(); }
        let (mut has_code, mut has_pad, mut pads_unique, mut max_pad_end) = (false, false, true, 0u32);
        for &(sa, sb, st) in spans {
            if st == Style::Code && sa < sb {
                has_code = true;
            } else if st == Style::CodePad {
                if sa >= sb || (has_pad && sa < max_pad_end) { pads_unique = false; }
                has_pad = true;
                max_pad_end = max_pad_end.max(sb);
            }
        }
        if !has_code { return Vec::new(); }
        let mut pad_index: Option<CodePadIndex> = None;
        let mut out = Vec::new();
        for (idx, &(a32, b32, st)) in spans.iter().enumerate() {
            if st != Style::Code || a32 >= b32 { continue; }
            let (a, b) = (a32 as usize, b32 as usize);
            let Some(raw) = resolved.text.get(a..b) else { continue };
            let Some(strokes) = parse_shortcut_inline(raw) else { continue };
            if links::links_overlap(&resolved.links, a, b) { continue; }
            let lead_pad = if !has_pad || (pads_unique && (a32 == 0 || a32 > max_pad_end)) {
                None
            } else if pads_unique && let Some(&(pa, pb, Style::CodePad)) = idx.checked_sub(1).and_then(|p| spans.get(p)) && pb == a32 {
                Some(pa as usize..pb as usize)
            } else {
                let table = pad_index.get_or_insert_with(|| CodePadIndex::build(spans));
                first_pad_match(&table.by_end, a32).map(|start| start as usize..a)
            };
            let trail_pad = if !has_pad || (pads_unique && b32 >= max_pad_end) {
                None
            } else if pads_unique && let Some(&(pa, pb, Style::CodePad)) = spans.get(idx + 1) && pa == b32 {
                Some(pa as usize..pb as usize)
            } else {
                let table = pad_index.get_or_insert_with(|| CodePadIndex::build(spans));
                first_pad_match(&table.by_start, b32).map(|end| b..end as usize)
            };
            // While streaming, an unclosed trailing code span has its closing pad stripped by
            // `stream::drop_closing_pad`; wait for the closing backtick so a span like
            // `` `⌘⇧K › Composer chrome` `` never flashes as keycaps mid-token.
            if self.streaming && trail_pad.is_none() && b >= resolved.text.len() {
                continue;
            }
            out.push(ShortcutHit { code_range: a..b, lead_pad, trail_pad, strokes });
        }
        out
    }

    /// Replaces each shortcut span's authored bytes with a zero-advance `U+2060` placeholder and
    /// conceals its narrow padding spaces (preserving zero-width `LRI`/`PDI` isolates and break
    /// opportunities so copy, partial selection, Find highlight reads, and RTL isolation keep
    /// exact source coordinates), mounting an in-flow keycap group in its place.
    pub(in crate::markdown) fn with_shortcuts(
        &self,
        mut e: El,
        hits: &[ShortcutHit],
        resolved: &Inline,
        highlights: &[(TextHighlight, u8)],
        font: TextStyle,
        color: Color,
    ) -> El {
        if hits.is_empty() {
            return e;
        }
        let g = cap_geom(self.s, font);
        let base_fill = self.s.code_bg;
        let base_ink = self
            .s
            .inline_code_text
            .or(self.flow.get().ink)
            .unwrap_or(color);
        let border = self.s.shortcut_border;
        let mut concealed = Vec::with_capacity(hits.len() * 2);
        let mut replacements = Vec::with_capacity(hits.len());
        let mut widths = [0.0f32; MAX_TOTAL_CAPS];
        for (idx, hit) in hits.iter().enumerate() {
            push_pad_conceal(&resolved.text, &hit.lead_pad, &mut concealed);
            replacements.push((hit.code_range.clone(), PLACEHOLDER));
            push_pad_conceal(&resolved.text, &hit.trail_pad, &mut concealed);

            let matched_hl = pick_highlight(highlights, &hit.code_range);
            let (fill, ink, hl_ring) = match matched_hl {
                Some(th) => (th.bg, th.fg.unwrap_or(base_ink), th.ring),
                None => (base_fill, base_ink, None),
            };
            let struck = resolved
                .spans
                .iter()
                .any(|&(sa, sb, st)| st == Style::Strike && (sa as usize) < hit.code_range.end && hit.code_range.start < (sb as usize));

            let box_w = fill_chord_widths(&hit.strokes, g, &mut widths);
            let slot = InlineBox::new(box_w, g.side).align(InlineAlign::TextCenter);
            let base_group = row_with_indexed_key(b"sc", idx)
                .transition(rune::Transition::none())
                .dir(rune::Direction::Ltr)
                .px(g.outer_pad)
                .center_y()
                .inert()
                .a11y_hidden();
            let group = if hit.strokes.stroke_count() == 1 {
                base_group.gap(g.gap).children(
                    hit.strokes
                        .stroke(0)
                        .iter()
                        .enumerate()
                        .map(|(i, cap)| build_cap_el(cap.as_str(), i, widths[i], g, fill, ink, hl_ring, border, struck)),
                )
            } else {
                const STROKE_KEYS: [&str; 3] = ["s0", "s1", "s2"];
                let mut flat_i = 0usize;
                base_group.gap(g.stroke_gap).children(hit.strokes.iter().enumerate().map(|(si, stroke)| {
                    let base_i = flat_i;
                    flat_i += stroke.len();
                    let stroke_row = if let Some(&k) = STROKE_KEYS.get(si) {
                        row().key(k)
                    } else {
                        row_with_indexed_key(b"s", si)
                    };
                    stroke_row.gap(g.gap).center_y().children(stroke.iter().enumerate().map(|(i, cap)| {
                        let fi = base_i + i;
                        build_cap_el(cap.as_str(), fi, widths[fi], g, fill, ink, hl_ring, border, struck)
                    }))
                }))
            };
            e = e.inline(hit.code_range.start, slot, group);
        }
        e = e.replace_ranges(replacements);
        if !concealed.is_empty() {
            e = e.conceal(concealed);
        }
        e
    }

    /// Adjusts table cell `(min, max)` content widths for shortcut spans rendered as keycap chips.
    pub(in crate::markdown) fn shortcut_content_widths(
        &self,
        resolved: &Inline,
        spans: &[Span],
        hits: &[ShortcutHit],
        font: TextStyle,
        (min, max): (f32, f32),
    ) -> (f32, f32) {
        if hits.is_empty() {
            return (min, max);
        }
        let g = cap_geom(self.s, font);
        let mut max = max;
        let mut widest = 0.0f32;
        let mut sub = Vec::new();
        let mut widths = [0.0f32; MAX_TOTAL_CAPS];
        for hit in hits {
            let full = hit.full_range();
            let text_w = resolved.text.get(full.clone()).map_or(0.0, |t| {
                let (fs, fe) = (full.start as u32, full.end as u32);
                sub.clear();
                sub.extend(spans.iter().filter(|sp| sp.start < fe && fs < sp.end).map(|sp| Span {
                    start: sp.start.max(fs) - fs,
                    end: sp.end.min(fe) - fs,
                    ..sp.clone()
                }));
                rune::text::measure(t, &sub, font, None).0
            });
            let box_w = fill_chord_widths(&hit.strokes, g, &mut widths);
            max += box_w - text_w;
            widest = widest.max(box_w);
        }
        let max = max.max(widest);
        (min.min(max).max(widest), max)
    }
}

#[cfg(test)]
#[path = "shortcuts_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "shortcuts_fast_tests.rs"]
mod fast_tests;
