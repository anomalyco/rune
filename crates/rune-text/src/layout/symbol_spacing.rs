//! Non-overlap guards for adjacent discrete symbols (math operators, arrows, dingbats, keyboard
//! glyphs) and stacked combining diacritics in fonts lacking complete `mark`/`mkmk` GPOS anchors.

use std::ops::Range;

use crate::engine::{BrokenParagraph, ClusterView, Glyph, GlyphRunView, PositionedItem, RunView};
use rune_font::{
    BitmapData, BitmapFormat, BitmapOrigin, Colr, F2Dot14, FontRef, GlyphId, GlyphScratch,
    OutlineSink, select_bitmap_glyph, tags,
};

use crate::fonts::fallback;

/// Minimum visual ink clearance between adjacent guarded symbols, as a fraction of font size.
const MIN_SYMBOL_GAP_EM: f32 = 0.08;
/// Minimum vertical ink clearance between stacked combining marks, as a fraction of font size.
const MIN_MARK_GAP_EM: f32 = 0.06;
/// Minimum overlap (in device px) required before triggering a retry spacing adjustment.
const OVERLAP_EPS_PX: f32 = 0.25;
/// Above-mark threshold (`bbox.y_min >= 0.48 em`, strictly above x-height; excludes dagesh/overlays).
const ABOVE_MARK_MIN_EM: f32 = 0.48;
/// Below-mark threshold (`bbox.y_max <= 0.02 em`, strictly at/below baseline).
const BELOW_MARK_MAX_EM: f32 = 0.02;

#[cfg(test)]
thread_local! {
    static GLYPH_BOUNDS_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn reset_glyph_bounds_calls() {
    GLYPH_BOUNDS_CALLS.with(|c| c.set(0));
}

#[cfg(test)]
pub(crate) fn glyph_bounds_calls() -> usize {
    GLYPH_BOUNDS_CALLS.with(std::cell::Cell::get)
}

/// Stack-backed normalized variation coordinates for up to 8 axes, spilling to the heap only for
/// unusually high-axis variable fonts.
enum RunCoords {
    Inline { buf: [F2Dot14; 8], len: usize },
    Heap(Vec<F2Dot14>),
}

impl RunCoords {
    fn from_run(run: &RunView<'_>) -> Self {
        let raw = run.normalized_coords();
        if raw.len() <= 8 {
            let mut buf = [F2Dot14::ZERO; 8];
            for (dst, src) in buf.iter_mut().zip(raw) {
                *dst = F2Dot14::from_raw(*src);
            }
            Self::Inline { buf, len: raw.len() }
        } else {
            Self::Heap(raw.iter().map(|&c| F2Dot14::from_raw(c)).collect())
        }
    }

    #[inline]
    fn as_slice(&self) -> &[F2Dot14] {
        match self {
            Self::Inline { buf, len } => &buf[..*len],
            Self::Heap(v) => v.as_slice(),
        }
    }
}

struct BoundsPen {
    x_min: f32,
    y_min: f32,
    x_max: f32,
    y_max: f32,
    any: bool,
}

impl BoundsPen {
    fn new() -> Self {
        Self {
            x_min: f32::INFINITY,
            y_min: f32::INFINITY,
            x_max: f32::NEG_INFINITY,
            y_max: f32::NEG_INFINITY,
            any: false,
        }
    }

    #[inline]
    fn add(&mut self, x: f32, y: f32) {
        self.x_min = self.x_min.min(x);
        self.y_min = self.y_min.min(y);
        self.x_max = self.x_max.max(x);
        self.y_max = self.y_max.max(y);
        self.any = true;
    }

    fn finish(self) -> Option<[f32; 4]> {
        self.any.then_some([self.x_min, self.y_min, self.x_max, self.y_max])
    }
}

impl OutlineSink for BoundsPen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.add(x, y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.add(x, y);
    }
    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.add(cx0, cy0);
        self.add(x, y);
    }
    fn curve_to(&mut self, c0x: f32, c0y: f32, c1x: f32, c1y: f32, x: f32, y: f32) {
        self.add(c0x, c0y);
        self.add(c1x, c1y);
        self.add(x, y);
    }
    fn close(&mut self) {}
}

fn glyph_bounds(
    font_ref: &FontRef<'_>,
    gid: u32,
    size: f32,
    coords: &[F2Dot14],
    scratch: &mut GlyphScratch,
) -> Option<[f32; 4]> {
    #[cfg(test)]
    GLYPH_BOUNDS_CALLS.with(|c| c.set(c.get() + 1));
    let gid = u16::try_from(gid).ok().map(GlyphId::new)?;
    let upem = f32::from(font_ref.head().ok()?.units_per_em);
    if !(size.is_finite() && size > 0.0 && upem > 0.0) {
        return None;
    }
    let mut pen = BoundsPen::new();
    font_ref.outline_glyph_scaled(gid, coords, size / upem, scratch, &mut pen).ok()?;
    pen.finish()
}

fn color_bitmap_bounds_x(font: &FontRef<'_>, gid: GlyphId, size: f32) -> Option<(f32, f32)> {
    if !size.is_finite() || size <= 0.0 {
        return None;
    }
    let bitmap = [BitmapFormat::Sbix, BitmapFormat::Cbdt]
        .into_iter()
        .find_map(|fmt| select_bitmap_glyph(font, fmt, Some(size), gid))?;
    if bitmap.ppem_x <= 0.0 {
        return None;
    }
    let src_w = match bitmap.data {
        BitmapData::Png(b) if b.len() >= 24 && &b[..8] == b"\x89PNG\r\n\x1a\n" => {
            u32::from_be_bytes([b[16], b[17], b[18], b[19]])
        }
        BitmapData::Bgra(_) => bitmap.width,
        _ => return None,
    };
    if src_w == 0 {
        return None;
    }
    let scale_x = size / bitmap.ppem_x;
    let left = match bitmap.placement_origin {
        BitmapOrigin::TopLeft => bitmap.inner_bearing_x * scale_x,
        BitmapOrigin::BottomLeft => {
            let upem = font.head().ok().map_or(0, |h| h.units_per_em);
            let outer_x = if upem > 0 { bitmap.bearing_x * bitmap.ppem_x / f32::from(upem) } else { 0.0 };
            (outer_x + bitmap.inner_bearing_x) * scale_x
        }
    };
    Some((left, left + src_w as f32 * scale_x))
}

/// Horizontal ink bounds `(x_min, x_max)` in px matching paint priority: COLR first, then
/// embedded colour bitmap (`sbix`/`CBDT`), then TrueType/CFF outlines, so hybrid fonts with
/// both a fallback outline and a wider colour bitmap (such as emoji keycaps
/// `1\u{FE0F}\u{20E3}2\u{FE0F}\u{20E3}`) measure their actual rendered width.
fn glyph_x_bounds(
    font_ref: &FontRef<'_>,
    gid: u32,
    size: f32,
    coords: &[F2Dot14],
    has_colr: bool,
    has_bitmap: bool,
    scratch: &mut GlyphScratch,
) -> Option<(f32, f32)> {
    let gid16 = u16::try_from(gid).ok().map(GlyphId::new)?;
    if has_colr && let Some(b) = Colr::glyph_bounds(font_ref, gid16, Some(size), coords) {
        return Some((b.x_min, b.x_max));
    }
    if has_bitmap && let Some(bounds) = color_bitmap_bounds_x(font_ref, gid16, size) {
        return Some(bounds);
    }
    glyph_bounds(font_ref, gid, size, coords, scratch).map(|[x_min, _, x_max, _]| (x_min, x_max))
}

#[inline]
fn is_ascii_ws_byte(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r')
}

/// Byte span covering every collision-guarded symbol in `text` that is not provably isolated by
/// ASCII whitespace on both sides, or `None` when no guarded symbol can collide with a neighbor.
pub(crate) fn guarded_symbol_span(text: &str) -> Option<Range<usize>> {
    let bytes = text.as_bytes();
    let mut min_byte = usize::MAX;
    let mut max_byte = 0usize;
    let mut i = 0usize;
    while let Some(rel) = bytes[i..].iter().position(|&b| b == 0xE2) {
        let at = i + rel;
        if let Some(ch) = text.get(at..).and_then(|s| s.chars().next()) {
            let end = at + ch.len_utf8();
            if fallback::is_collision_guarded_symbol(ch) {
                let left_ws = at == 0 || is_ascii_ws_byte(bytes[at - 1]);
                let right_ws = end == bytes.len()
                    || (is_ascii_ws_byte(bytes[end]) && bytes.get(end + 1).is_none_or(|&b| b < 0x80));
                if ch == '\u{20E3}' || !(left_ws && right_ws) {
                    min_byte = min_byte.min(at);
                    max_byte = max_byte.max(end);
                }
            }
            i = end;
        } else {
            i = at + 1;
        }
    }
    (min_byte < max_byte).then_some(min_byte..max_byte)
}

enum LazyRunXFont<'r> {
    Unloaded,
    Unavailable,
    Ready {
        font_ref: FontRef<'r>,
        coords: RunCoords,
        scratch: GlyphScratch,
        has_colr: bool,
        has_bitmap: bool,
    },
}

#[derive(Clone, Copy)]
enum ClusterInk {
    Unresolved,
    Empty,
    Box(f32, f32),
}

struct RawCluster<'a> {
    cl: ClusterView<'a>,
    run_idx: usize,
    pen_x: f32,
    font_size: f32,
    range: Range<usize>,
    guarded: bool,
    ink: ClusterInk,
}

fn resolve_cluster_ink<'r>(
    raw: &mut RawCluster<'_>,
    runs: &'r [RunView<'_>],
    run_fonts: &mut [LazyRunXFont<'r>],
) -> Option<(f32, f32)> {
    match raw.ink {
        ClusterInk::Box(l, r) => return Some((l, r)),
        ClusterInk::Empty => return None,
        ClusterInk::Unresolved => {}
    }
    if crate::fonts::WEB_PLATFORM_TEXT {
        return None;
    }
    let font_entry = &mut run_fonts[raw.run_idx];
    if matches!(font_entry, LazyRunXFont::Unloaded) {
        let run = &runs[raw.run_idx];
        let font = run.font();
        *font_entry = match FontRef::from_index(font.blob.as_ref(), font.index) {
            Ok(font_ref) => {
                let coords = RunCoords::from_run(run);
                let has_colr = font_ref.table_data(tags::COLR).is_some();
                let has_bitmap = font_ref.table_data(tags::SBIX).is_some()
                    || font_ref.table_data(tags::CBDT).is_some();
                LazyRunXFont::Ready { font_ref, coords, scratch: GlyphScratch::new(), has_colr, has_bitmap }
            }
            Err(_) => LazyRunXFont::Unavailable,
        };
    }
    let LazyRunXFont::Ready { font_ref, coords, scratch, has_colr, has_bitmap } = font_entry else {
        raw.ink = ClusterInk::Empty;
        return None;
    };
    let mut ink_left = f32::INFINITY;
    let mut ink_right = f32::NEG_INFINITY;
    let mut gx = raw.pen_x;
    for g in raw.cl.glyphs() {
        if let Some((x_min, x_max)) = glyph_x_bounds(
            font_ref,
            g.id,
            raw.font_size,
            coords.as_slice(),
            *has_colr,
            *has_bitmap,
            scratch,
        ) {
            ink_left = ink_left.min(gx + g.x + x_min);
            ink_right = ink_right.max(gx + g.x + x_max);
        }
        gx += g.advance;
    }
    if ink_left.is_finite() && ink_right.is_finite() && ink_left < ink_right {
        raw.ink = ClusterInk::Box(ink_left, ink_right);
        Some((ink_left, ink_right))
    } else {
        raw.ink = ClusterInk::Empty;
        None
    }
}

fn has_whitespace_between(text: &str, a: &Range<usize>, b: &Range<usize>) -> bool {
    let between = if a.end <= b.start {
        text.get(a.end..b.start)
    } else if b.end <= a.start {
        text.get(b.end..a.start)
    } else {
        None
    };
    between.is_some_and(|s| s.chars().any(char::is_whitespace))
}

#[allow(clippy::too_many_arguments)]
fn check_pair_overlap(
    text: &str,
    scale: f32,
    a: &RawCluster<'_>,
    a_ink: (f32, f32),
    b: &RawCluster<'_>,
    b_ink: (f32, f32),
    exact: &[(Range<usize>, f32)],
    extras: &mut Vec<(Range<usize>, f32)>,
    base_at: &impl Fn(usize) -> f32,
) {
    if a.range.is_empty()
        || a.range == b.range
        || !text.is_char_boundary(a.range.start)
        || !text.is_char_boundary(a.range.end)
        || has_whitespace_between(text, &a.range, &b.range)
    {
        return;
    }
    let min_gap = (MIN_SYMBOL_GAP_EM * a.font_size.min(b.font_size)).max(1.0);
    let overlap = (a_ink.1 + min_gap) - b_ink.0;
    if overlap > OVERLAP_EPS_PX {
        let current = exact
            .iter()
            .rev()
            .find(|(r, _)| r.contains(&a.range.start))
            .map_or_else(|| base_at(a.range.start), |(_, v)| *v);
        extras.push((a.range.clone(), current + overlap / scale));
    }
}

/// Inspects `layout` for adjacent discrete symbols whose outline ink boxes collide or crowd
/// tighter than `max(0.08 em, 1.0 px)` (for example `≤≥→⇒`, `∑∫√∞`, `✂✈✉`, `⌫⏎⇥⎋`, or
/// cross-fallback transitions), and appends coalesced `LetterSpacing` adjustments into `exact`.
pub(crate) fn merge_symbol_spacing(
    layout: &BrokenParagraph,
    text: &str,
    scale: f32,
    exact: &mut Vec<(Range<usize>, f32)>,
    base_at: impl Fn(usize) -> f32,
) {
    if text.is_ascii() || !scale.is_finite() || scale <= 0.0 {
        return;
    }
    let Some(span) = guarded_symbol_span(text) else {
        return;
    };
    let mut runs: Vec<RunView<'_>> = Vec::new();
    let mut raw: Vec<RawCluster<'_>> = Vec::new();
    let mut extras: Vec<(Range<usize>, f32)> = Vec::new();
    for line in layout.lines() {
        let lr = line.text_range();
        if lr.start >= lr.end || lr.end <= span.start || lr.start >= span.end {
            continue;
        }
        runs.clear();
        raw.clear();
        let mut any_guarded = false;
        let mut line_has_rtl = false;
        for item in line.items() {
            let PositionedItem::GlyphRun(glyph_run) = item else { continue };
            let run = glyph_run.run();
            let font_size = run.font_size();
            if crate::is_hidden_size(font_size) || font_size <= 0.0 {
                continue;
            }
            line_has_rtl |= run.is_rtl();
            let run_idx = runs.len();
            runs.push(run);
            let mut pen_x = glyph_run.offset();
            for cl in glyph_run.visual_clusters() {
                let range = cl.text_range();
                let adv = cl.advance();
                let slice = text.get(range.clone()).unwrap_or_default();
                let is_ws = slice.is_empty() || slice.chars().all(char::is_whitespace);
                if !is_ws {
                    let guarded = slice.chars().any(fallback::is_collision_guarded_symbol);
                    any_guarded |= guarded;
                    raw.push(RawCluster {
                        cl,
                        run_idx,
                        pen_x,
                        font_size,
                        range,
                        guarded,
                        ink: ClusterInk::Unresolved,
                    });
                }
                pen_x += adv;
            }
        }
        if !any_guarded || raw.len() < 2 {
            continue;
        }
        let mut run_fonts: Vec<LazyRunXFont<'_>> = Vec::new();
        run_fonts.resize_with(runs.len(), || LazyRunXFont::Unloaded);
        for g in 0..raw.len() {
            if !raw[g].guarded {
                continue;
            }
            let Some(g_ink) = resolve_cluster_ink(&mut raw[g], &runs, &mut run_fonts) else {
                continue;
            };
            // Left visual pair `(prev, g)` — emitted only when `prev` is not itself guarded
            // (guarded `prev` already emitted `(prev, g)` as its right pair).
            for i in (0..g).rev() {
                if !line_has_rtl
                    && raw[i].range.end <= raw[g].range.start
                    && has_whitespace_between(text, &raw[i].range, &raw[g].range)
                {
                    break;
                }
                let Some(a_ink) = resolve_cluster_ink(&mut raw[i], &runs, &mut run_fonts) else {
                    continue;
                };
                if !raw[i].guarded {
                    check_pair_overlap(
                        text,
                        scale,
                        &raw[i],
                        a_ink,
                        &raw[g],
                        g_ink,
                        exact,
                        &mut extras,
                        &base_at,
                    );
                }
                break;
            }
            // Right visual pair `(g, next)`.
            for j in (g + 1)..raw.len() {
                if !line_has_rtl
                    && raw[g].range.end <= raw[j].range.start
                    && has_whitespace_between(text, &raw[g].range, &raw[j].range)
                {
                    break;
                }
                let Some(b_ink) = resolve_cluster_ink(&mut raw[j], &runs, &mut run_fonts) else {
                    continue;
                };
                check_pair_overlap(
                    text,
                    scale,
                    &raw[g],
                    g_ink,
                    &raw[j],
                    b_ink,
                    exact,
                    &mut extras,
                    &base_at,
                );
                break;
            }
        }
    }
    if !extras.is_empty() {
        exact.extend(extras);
    }
}

/// Whether an RTL run's clusters emit zero-advance combining marks ahead of their base glyph
/// (`[mark2, mark1, base]`, as native RTL scripts like Arabic and Hebrew do) rather than after
/// their base (`[base, mark1, mark2]`, as HarfRust emits for LTR scripts forced RTL via `U+202E`).
fn marks_precede_base(run: &RunView<'_>) -> bool {
    for cluster in run.visual_clusters() {
        let mut saw_zero = false;
        for g in cluster.glyphs() {
            if g.advance == 0.0 {
                saw_zero = true;
            } else if saw_zero {
                return true;
            } else {
                break;
            }
        }
    }
    false
}

/// Adjusts a zero-advance mark glyph's Y-down offset `g.y` against the current cluster's vertical
/// ink envelope, lazily evaluating `base`'s outline only when `g` itself is an above- or
/// below-baseline mark. Returns `None` when `g` has no outline, else `Some((y, adjusted))`.
#[allow(clippy::too_many_arguments)]
fn resolve_mark_y(
    font_ref: &FontRef<'_>,
    coords: &[F2Dot14],
    font_size: f32,
    g: Glyph,
    base: (u32, f32),
    env: &mut Option<(f32, f32)>,
    env_ready: &mut bool,
    scratch: &mut GlyphScratch,
) -> Option<(f32, bool)> {
    let [_, y_min, _, y_max] = glyph_bounds(font_ref, g.id, font_size, coords, scratch)?;
    let mut y = g.y;
    let m_top = y - y_max;
    let m_bot = y - y_min;
    let above_thresh = ABOVE_MARK_MIN_EM * font_size;
    let below_thresh = BELOW_MARK_MAX_EM * font_size;
    let is_above = m_bot <= -above_thresh;
    let is_below = !is_above && m_top >= -below_thresh;
    if !is_above && !is_below {
        return Some((y, false));
    }
    if !*env_ready {
        let (base_id, base_y) = base;
        *env = glyph_bounds(font_ref, base_id, font_size, coords, scratch)
            .map(|[_, by_min, _, by_max]| (base_y - by_max, base_y - by_min));
        *env_ready = true;
    }
    let Some((env_top, env_bot)) = *env else {
        return Some((y, false));
    };
    let min_gap = (MIN_MARK_GAP_EM * font_size).max(1.0);
    let mut adjusted = false;
    if is_above {
        if m_bot + min_gap > env_top && m_top < env_bot && env_top < -above_thresh {
            y += (env_top - min_gap) - m_bot;
            adjusted = true;
        }
        *env = Some((env_top.min(y - y_max), env_bot));
    } else {
        if m_top - min_gap < env_bot && m_bot > env_top && env_bot > -below_thresh {
            y += (env_bot + min_gap) - m_top;
            adjusted = true;
        }
        *env = Some((env_top, env_bot.max(y - y_min)));
    }
    Some((y, adjusted))
}

enum MarkYFont<'a> {
    Unloaded,
    Unavailable,
    Ready { font_ref: FontRef<'a>, coords: RunCoords, scratch: GlyphScratch },
}

/// Streaming single-pass stacked-mark Y-offset adjuster for one `GlyphRun`.
///
/// On LTR runs (the common case), construction does zero glyph iteration, zero `FontRef` parsing,
/// and zero allocations, and every positive-advance glyph takes a 2-branch inline fast path. Only
/// runs that actually encounter a zero-advance mark after a base glyph open `FontRef` and inspect
/// outlines lazily (`O(marks)` instead of `O(run_len)`). RTL runs delegate to [`run_mark_y_offsets`].
pub(crate) struct RunMarkY<'a> {
    rtl: Option<(Vec<f32>, usize)>,
    active: bool,
    font_size: f32,
    last_base: Option<(u32, f32)>,
    env: Option<(f32, f32)>,
    env_ready: bool,
    last_empty_gid: Option<u32>,
    font: MarkYFont<'a>,
}

impl<'a> RunMarkY<'a> {
    #[inline]
    fn disabled() -> Self {
        Self {
            rtl: None,
            active: false,
            font_size: 0.0,
            last_base: None,
            env: None,
            env_ready: false,
            last_empty_gid: None,
            font: MarkYFont::Unloaded,
        }
    }

    #[inline]
    pub(crate) fn new(glyph_run: &'a GlyphRunView<'_>) -> Self {
        let run = glyph_run.run();
        let font_size = run.font_size();
        if crate::is_hidden_size(font_size) || font_size <= 0.0 || run.raw().has_mark_pos() {
            return Self::disabled();
        }
        if run.is_rtl() {
            return Self::new_rtl(glyph_run);
        }
        Self {
            rtl: None,
            active: true,
            font_size,
            last_base: None,
            env: None,
            env_ready: false,
            last_empty_gid: None,
            font: MarkYFont::Unloaded,
        }
    }

    #[cold]
    fn new_rtl(glyph_run: &GlyphRunView<'_>) -> Self {
        match run_mark_y_offsets(glyph_run) {
            Some(ys) => Self { rtl: Some((ys, 0)), ..Self::disabled() },
            None => Self::disabled(),
        }
    }

    #[inline]
    pub(crate) fn next_y(&mut self, glyph_run: &'a GlyphRunView<'_>, g: Glyph) -> f32 {
        if !self.active {
            return match &mut self.rtl {
                Some((ys, idx)) => {
                    let i = *idx;
                    *idx = i + 1;
                    ys.get(i).copied().unwrap_or(g.y)
                }
                None => g.y,
            };
        }
        if g.advance != 0.0 {
            self.last_base = Some((g.id, g.y));
            self.env_ready = false;
            return g.y;
        }
        self.next_y_slow(glyph_run, g)
    }

    /// Advances mark-stacking state across a horizontally culled offscreen glyph: skips non-zero
    /// advance bases in O(1) while preserving exact mark-stacking envelope updates on zero-advance
    /// marks so a skipped mark preceding a visible mark on the same base stays 0-ULP identical.
    #[inline]
    pub(crate) fn skip(&mut self, glyph_run: &'a crate::GlyphRunView<'_>, g: Glyph) {
        if !self.active {
            if let Some((_, idx)) = &mut self.rtl {
                *idx += 1;
            }
            return;
        }
        if g.advance != 0.0 {
            self.last_base = Some((g.id, g.y));
            self.env_ready = false;
            return;
        }
        let _ = self.next_y_slow(glyph_run, g);
    }

    #[cold]
    fn next_y_slow(&mut self, glyph_run: &'a GlyphRunView<'_>, g: Glyph) -> f32 {
        if crate::fonts::WEB_PLATFORM_TEXT { return g.y; }
        let Some(base) = self.last_base else {
            return g.y;
        };
        if self.last_empty_gid == Some(g.id) {
            return g.y;
        }
        if matches!(self.font, MarkYFont::Unloaded) {
            let run = glyph_run.run();
            let font = run.font();
            self.font = match FontRef::from_index(font.blob.as_ref(), font.index) {
                Ok(font_ref) => MarkYFont::Ready {
                    font_ref,
                    coords: RunCoords::from_run(&run),
                    scratch: GlyphScratch::new(),
                },
                Err(_) => MarkYFont::Unavailable,
            };
        }
        let MarkYFont::Ready { font_ref, coords, scratch } = &mut self.font else {
            return g.y;
        };
        match resolve_mark_y(
            font_ref,
            coords.as_slice(),
            self.font_size,
            g,
            base,
            &mut self.env,
            &mut self.env_ready,
            scratch,
        ) {
            Some((y, _)) => y,
            None => {
                self.last_empty_gid = Some(g.id);
                g.y
            }
        }
    }
}

/// Computes adjusted Y-down glyph offsets for `glyph_run` when stacked above/below combining marks
/// vertically collide in a font lacking `mark`/`mkmk` GPOS anchors (such as `a\u{0308}\u{0304}`,
/// `\u{00E4}\u{0304}`, or RTL Arabic/Hebrew stacked diacritics).
///
/// Handles LTR runs, RLO-overridden RTL runs (`[base, mark1, mark2]`), and native RTL runs
/// (`[mark2, mark1, base]`), returning offsets indexed in `glyph_run.glyphs()` visual order.
/// Returns `None` on runs without zero-advance marks or runs whose marks are already cleanly
/// separated by GPOS, paying zero outline-inspection cost on ordinary text.
#[cold]
pub(crate) fn run_mark_y_offsets(glyph_run: &GlyphRunView<'_>) -> Option<Vec<f32>> {
    let run = glyph_run.run();
    let font_size = run.font_size();
    if crate::is_hidden_size(font_size) || font_size <= 0.0 || run.raw().has_mark_pos() {
        return None;
    }
    let mut has_zero_adv = false;
    let mut count = 0usize;
    for g in glyph_run.glyphs() {
        count += 1;
        if g.advance == 0.0 {
            has_zero_adv = true;
        }
    }
    if !has_zero_adv || count < 2 {
        return None;
    }
    let glyphs: Vec<Glyph> = glyph_run.glyphs().collect();
    let reverse = run.is_rtl() && marks_precede_base(&run);
    let mut font = MarkYFont::Unloaded;
    let mut last_base: Option<(u32, f32)> = None;
    let mut env: Option<(f32, f32)> = None;
    let mut env_ready = false;
    let mut last_empty_gid: Option<u32> = None;
    let mut ys: Option<Vec<f32>> = None;
    for step in 0..glyphs.len() {
        let idx = if reverse { glyphs.len() - 1 - step } else { step };
        let g = glyphs[idx];
        if g.advance != 0.0 {
            last_base = Some((g.id, g.y));
            env_ready = false;
            continue;
        }
        let Some(base) = last_base else {
            continue;
        };
        if last_empty_gid == Some(g.id) {
            continue;
        }
        if crate::fonts::WEB_PLATFORM_TEXT { continue; }
        if matches!(font, MarkYFont::Unloaded) {
            let run_font = run.font();
            font = match FontRef::from_index(run_font.blob.as_ref(), run_font.index) {
                Ok(font_ref) => MarkYFont::Ready {
                    font_ref,
                    coords: RunCoords::from_run(&run),
                    scratch: GlyphScratch::new(),
                },
                Err(_) => MarkYFont::Unavailable,
            };
        }
        let MarkYFont::Ready { font_ref, coords, scratch } = &mut font else {
            return None;
        };
        match resolve_mark_y(
            font_ref,
            coords.as_slice(),
            font_size,
            g,
            base,
            &mut env,
            &mut env_ready,
            scratch,
        ) {
            Some((y, adjusted)) => {
                if adjusted {
                    let out = ys.get_or_insert_with(|| glyphs.iter().map(|gl| gl.y).collect());
                    out[idx] = y;
                }
            }
            None => {
                last_empty_gid = Some(g.id);
            }
        }
    }
    ys
}

#[cfg(test)]
#[path = "symbol_spacing_tests.rs"]
mod tests;
