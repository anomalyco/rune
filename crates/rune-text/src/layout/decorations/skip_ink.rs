//! Cached glyph-outline ink-skipping (`text-decoration-skip-ink`) for underlines and overlines.
//!
//! Uses Blink's intercept model (band inset by `0.5` device px to ignore light touches, one stroke
//! thickness of horizontal padding capped at `13` logical px, unbroken for CJK, emoji, bitmap
//! color fonts, slashes, backslashes, and underscores) paired with Firefox's sliver rule (drop
//! surviving pieces narrower than `max(1.0, pad * 0.5)` device px).

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};

use rune_core::HashMap as FxHashMap;
use rune_core::SmallVec;
use rune_core::rest_hooks::{register_thread_rest_hook, register_thread_trim_hook};
use rune_font::{F2Dot14, FontRef, GlyphId, GlyphScratch, OutlineSink, tags};

use crate::engine::shaped::{RUN_FLAG_IS_CJK, RUN_FLAG_IS_EMOJI};
use crate::{LineView, PositionedItem, is_hidden_size};

/// `tan(12°)` matching `crate::SYNTHETIC_OBLIQUE`.
const SYNTHETIC_OBLIQUE_TAN: f32 = 0.212_556_57;
const _: () = assert!(crate::SYNTHETIC_OBLIQUE == 12);

/// Characters whose glyphs never break an underline or overline (slashes, backslashes, underscores).
const NO_SKIP_CHARS: [char; 9] = [
    '/', '\\', '_', '\u{2044}', '\u{2215}', '\u{2216}', '\u{FF0F}', '\u{FF3C}', '\u{FF3F}',
];

/// Ignore ink reaching less than `0.5` device px into the decoration band (Blink).
const LIGHT_TOUCH_PX: f32 = 0.5;
/// Maximum horizontal padding on each side of glyph ink in logical px (Blink).
const MAX_PAD_PT: f32 = 13.0;
/// Squared curve-flattening tolerance in device px (`0.25^2`).
const FLAT_TOL_SQ: f32 = 0.0625;
const MAX_SUBDIV_DEPTH: u8 = 6;

/// Bounded per-thread cache limits.
const MAX_FACE_META: usize = 64;
const MAX_INTERCEPT_ENTRIES: usize = 2048;
const MAX_INTERCEPT_EXTRA_BYTES: usize = 64 * 1024;
const MAX_SCRATCH_CAP: usize = 256;

const FLAG_SKEW: u16 = 1 << 0;
const FLAG_BOLD: u16 = 1 << 1;

#[derive(Clone, Copy)]
struct FaceMeta {
    upem: f32,
    skip_face: bool,
    no_skip_gids: [u16; NO_SKIP_CHARS.len()],
    no_skip_len: u8,
}

impl FaceMeta {
    fn from_font(font: &FontRef<'_>) -> Self {
        let upem = font.head().map_or(0.0, |h| f32::from(h.units_per_em));
        let skip_face = upem <= 0.0
            || font.table_record(tags::SBIX).is_some()
            || font.table_record(tags::CBDT).is_some();
        let mut no_skip_gids = [0u16; NO_SKIP_CHARS.len()];
        let mut no_skip_len = 0u8;
        if !skip_face && let Ok(cmap) = font.cmap() {
            for ch in NO_SKIP_CHARS {
                if let Some(gid) = cmap.map(ch)
                    && gid.0 != 0
                    && !no_skip_gids[..no_skip_len as usize].contains(&gid.0)
                {
                    no_skip_gids[no_skip_len as usize] = gid.0;
                    no_skip_len += 1;
                }
            }
        }
        Self { upem, skip_face, no_skip_gids, no_skip_len }
    }

    #[inline]
    fn invalid() -> Self {
        Self { upem: 0.0, skip_face: true, no_skip_gids: [0; NO_SKIP_CHARS.len()], no_skip_len: 0 }
    }

    #[inline]
    fn is_no_skip_glyph(&self, gid: u16) -> bool {
        self.no_skip_gids[..self.no_skip_len as usize].contains(&gid)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct InterceptKey {
    font_id: u64,
    coords_key: u64,
    font_index: u32,
    size_q: i32,
    y_lo_q: i32,
    y_hi_q: i32,
    glyph_id: u16,
    flags: u16,
}

enum Intercepts {
    Empty,
    One([f32; 2]),
    Two([[f32; 2]; 2]),
    Many(Box<[[f32; 2]]>),
}

impl Intercepts {
    fn from_merged(spans: &[[f32; 2]]) -> Self {
        match spans {
            [] => Self::Empty,
            [a] => Self::One(*a),
            [a, b] => Self::Two([*a, *b]),
            many => Self::Many(many.into()),
        }
    }

    #[inline]
    fn as_slice(&self) -> &[[f32; 2]] {
        match self {
            Self::Empty => &[],
            Self::One(a) => std::slice::from_ref(a),
            Self::Two(ab) => ab.as_slice(),
            Self::Many(v) => v,
        }
    }

    #[inline]
    fn extra_bytes(&self) -> usize {
        match self {
            Self::Many(v) => v.len() * std::mem::size_of::<[f32; 2]>(),
            _ => 0,
        }
    }
}

struct SkipInkCache {
    faces: FxHashMap<(u64, u32), FaceMeta>,
    intercepts: FxHashMap<InterceptKey, Intercepts>,
    extra_bytes: usize,
    glyph_scratch: GlyphScratch,
    coords_buf: Vec<F2Dot14>,
    spans_buf: Vec<[f32; 2]>,
    crossings: [Vec<(f32, i8)>; 3],
}

impl Default for SkipInkCache {
    fn default() -> Self {
        Self {
            faces: FxHashMap::default(),
            intercepts: FxHashMap::default(),
            extra_bytes: 0,
            glyph_scratch: GlyphScratch::new(),
            coords_buf: Vec::new(),
            spans_buf: Vec::new(),
            crossings: [Vec::new(), Vec::new(), Vec::new()],
        }
    }
}

impl SkipInkCache {
    fn face_meta<'a>(
        &mut self,
        font_id: u64,
        font_index: u32,
        data: &'a [u8],
        parsed: &mut Option<FontRef<'a>>,
    ) -> FaceMeta {
        if let Some(&meta) = self.faces.get(&(font_id, font_index)) {
            return meta;
        }
        let meta = match FontRef::from_index(data, font_index) {
            Ok(font) => {
                let m = FaceMeta::from_font(&font);
                *parsed = Some(font);
                m
            }
            Err(_) => FaceMeta::invalid(),
        };
        if self.faces.len() >= MAX_FACE_META {
            self.faces.clear();
        }
        self.faces.insert((font_id, font_index), meta);
        meta
    }

    #[allow(clippy::too_many_arguments)]
    fn push_glyph_gaps<'a>(
        &mut self,
        key: InterceptKey,
        data: &'a [u8],
        parsed: &mut Option<FontRef<'a>>,
        upem: f32,
        font_size_px: f32,
        raw_coords: &[i16],
        pen_x: f32,
        pad: f32,
        x0: f32,
        x1: f32,
        gaps: &mut SmallVec<(f32, f32), 8>,
    ) {
        if !self.intercepts.contains_key(&key) {
            let font = match parsed.as_ref() {
                Some(f) => f,
                None => match FontRef::from_index(data, key.font_index) {
                    Ok(f) => parsed.insert(f),
                    Err(_) => return,
                },
            };
            let entry = self.compute_intercepts(font, key, upem, font_size_px, raw_coords);
            let add_bytes = entry.extra_bytes();
            if self.intercepts.len() >= MAX_INTERCEPT_ENTRIES
                || self.extra_bytes.saturating_add(add_bytes) > MAX_INTERCEPT_EXTRA_BYTES
            {
                self.intercepts.clear();
                self.extra_bytes = 0;
            }
            if add_bytes <= MAX_INTERCEPT_EXTRA_BYTES {
                self.extra_bytes += add_bytes;
                self.intercepts.insert(key, entry);
            } else {
                append_gaps(entry.as_slice(), pen_x, pad, x0, x1, gaps);
                return;
            }
        }
        if let Some(entry) = self.intercepts.get(&key) {
            append_gaps(entry.as_slice(), pen_x, pad, x0, x1, gaps);
        }
    }

    fn compute_intercepts(
        &mut self,
        font: &FontRef<'_>,
        key: InterceptKey,
        upem: f32,
        font_size_px: f32,
        raw_coords: &[i16],
    ) -> Intercepts {
        #[cfg(test)]
        OUTLINE_EVALS.with(|c| c.set(c.get() + 1));

        let y_lo = key.y_lo_q as f32 / 16.0;
        let y_hi = key.y_hi_q as f32 / 16.0;
        let y_mid = (y_lo + y_hi) * 0.5;
        let sample_count = if y_hi - y_lo > 1e-4 { 3 } else { 1 };
        let sample_ys = if sample_count == 3 { [y_lo, y_mid, y_hi] } else { [y_mid, y_mid, y_mid] };
        let skew_tan = if (key.flags & FLAG_SKEW) != 0 { SYNTHETIC_OBLIQUE_TAN } else { 0.0 };

        self.coords_buf.clear();
        self.coords_buf.extend(raw_coords.iter().map(|&c| F2Dot14::from_raw(c)));
        self.spans_buf.clear();
        for c in &mut self.crossings {
            c.clear();
        }

        let scale = font_size_px / upem;
        let ok = {
            let mut pen = InterceptPen {
                y_lo,
                y_hi,
                sample_ys,
                sample_count,
                skew_tan,
                start: (0.0, 0.0),
                cur: (0.0, 0.0),
                open: false,
                spans: &mut self.spans_buf,
                crossings: &mut self.crossings,
            };
            let res = self.glyph_scratch.with_font_id(key.font_id, key.font_index, |gs| {
                font.outline_glyph_scaled(GlyphId::new(key.glyph_id), &self.coords_buf, scale, gs, &mut pen)
            });
            pen.close();
            res.is_ok()
        };
        if !ok {
            self.cap_scratch();
            return Intercepts::Empty;
        }

        for row in &mut self.crossings[..sample_count] {
            if row.len() < 2 {
                continue;
            }
            row.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
            let mut winding = 0i32;
            let mut enter = 0.0f32;
            for &(x, dir) in row.iter() {
                if winding == 0 {
                    enter = x;
                }
                winding += i32::from(dir);
                if winding == 0 {
                    self.spans_buf.push([enter, x]);
                }
            }
        }

        if self.spans_buf.is_empty() {
            self.cap_scratch();
            return Intercepts::Empty;
        }

        if (key.flags & FLAG_BOLD) != 0 {
            let bold_pad = (font_size_px * 0.02).max(0.25);
            for s in &mut self.spans_buf {
                s[0] -= bold_pad;
                s[1] += bold_pad;
            }
        }

        self.spans_buf.sort_unstable_by(|a, b| a[0].total_cmp(&b[0]));
        let mut merged = 1usize;
        for i in 1..self.spans_buf.len() {
            let s = self.spans_buf[i];
            if s[0] <= self.spans_buf[merged - 1][1] + 1e-3 {
                self.spans_buf[merged - 1][1] = self.spans_buf[merged - 1][1].max(s[1]);
            } else {
                self.spans_buf[merged] = s;
                merged += 1;
            }
        }
        let out = Intercepts::from_merged(&self.spans_buf[..merged]);
        self.cap_scratch();
        out
    }

    fn cap_scratch(&mut self) {
        if self.coords_buf.capacity() > MAX_SCRATCH_CAP {
            self.coords_buf.clear();
            self.coords_buf.shrink_to(MAX_SCRATCH_CAP);
        }
        if self.spans_buf.capacity() > MAX_SCRATCH_CAP {
            self.spans_buf.clear();
            self.spans_buf.shrink_to(MAX_SCRATCH_CAP);
        }
        for c in &mut self.crossings {
            if c.capacity() > MAX_SCRATCH_CAP {
                c.clear();
                c.shrink_to(MAX_SCRATCH_CAP);
            }
        }
    }
}

#[inline]
fn append_gaps(
    spans: &[[f32; 2]],
    pen_x: f32,
    pad: f32,
    x0: f32,
    x1: f32,
    gaps: &mut SmallVec<(f32, f32), 8>,
) {
    for &[ix0, ix1] in spans {
        let gx0 = pen_x + ix0 - pad;
        let gx1 = pen_x + ix1 + pad;
        if gx1 > x0 && gx0 < x1 {
            gaps.push((gx0.max(x0), gx1.min(x1)));
        }
    }
}

struct InterceptPen<'a> {
    y_lo: f32,
    y_hi: f32,
    sample_ys: [f32; 3],
    sample_count: usize,
    skew_tan: f32,
    start: (f32, f32),
    cur: (f32, f32),
    open: bool,
    spans: &'a mut Vec<[f32; 2]>,
    crossings: &'a mut [Vec<(f32, i8)>; 3],
}

impl InterceptPen<'_> {
    #[inline]
    fn pt(&self, x: f32, y: f32) -> (f32, f32) {
        (x + y * self.skew_tan, y)
    }

    fn seg(&mut self, a: (f32, f32), b: (f32, f32)) {
        if !a.0.is_finite() || !a.1.is_finite() || !b.0.is_finite() || !b.1.is_finite() {
            return;
        }
        if a.1.max(b.1) < self.y_lo || a.1.min(b.1) > self.y_hi {
            return;
        }
        let dy = b.1 - a.1;
        if dy.abs() <= 1e-6 {
            self.spans.push([a.0.min(b.0), a.0.max(b.0)]);
            return;
        }
        let inv_dy = 1.0 / dy;
        let t0 = ((self.y_lo - a.1) * inv_dy).clamp(0.0, 1.0);
        let t1 = ((self.y_hi - a.1) * inv_dy).clamp(0.0, 1.0);
        let xa = a.0 + (b.0 - a.0) * t0;
        let xb = a.0 + (b.0 - a.0) * t1;
        self.spans.push([xa.min(xb), xa.max(xb)]);
        for i in 0..self.sample_count {
            let ys = self.sample_ys[i];
            if a.1 <= ys && ys < b.1 {
                self.crossings[i].push((a.0 + (b.0 - a.0) * ((ys - a.1) * inv_dy), 1));
            } else if b.1 <= ys && ys < a.1 {
                self.crossings[i].push((a.0 + (b.0 - a.0) * ((ys - a.1) * inv_dy), -1));
            }
        }
    }

    fn quad(&mut self, p0: (f32, f32), p1: (f32, f32), p2: (f32, f32), depth: u8) {
        if p0.1.max(p1.1).max(p2.1) < self.y_lo || p0.1.min(p1.1).min(p2.1) > self.y_hi {
            return;
        }
        let dx = p1.0 - 0.5 * (p0.0 + p2.0);
        let dy = p1.1 - 0.5 * (p0.1 + p2.1);
        if depth >= MAX_SUBDIV_DEPTH || dx * dx + dy * dy <= FLAT_TOL_SQ {
            self.seg(p0, p2);
            return;
        }
        let p01 = mid(p0, p1);
        let p12 = mid(p1, p2);
        let p012 = mid(p01, p12);
        self.quad(p0, p01, p012, depth + 1);
        self.quad(p012, p12, p2, depth + 1);
    }

    fn cubic(&mut self, p0: (f32, f32), p1: (f32, f32), p2: (f32, f32), p3: (f32, f32), depth: u8) {
        if p0.1.max(p1.1).max(p2.1).max(p3.1) < self.y_lo
            || p0.1.min(p1.1).min(p2.1).min(p3.1) > self.y_hi
        {
            return;
        }
        let d1x = p1.0 - (2.0 * p0.0 + p3.0) * (1.0 / 3.0);
        let d1y = p1.1 - (2.0 * p0.1 + p3.1) * (1.0 / 3.0);
        let d2x = p2.0 - (p0.0 + 2.0 * p3.0) * (1.0 / 3.0);
        let d2y = p2.1 - (p0.1 + 2.0 * p3.1) * (1.0 / 3.0);
        if depth >= MAX_SUBDIV_DEPTH
            || (d1x * d1x + d1y * d1y <= FLAT_TOL_SQ && d2x * d2x + d2y * d2y <= FLAT_TOL_SQ)
        {
            self.seg(p0, p3);
            return;
        }
        let p01 = mid(p0, p1);
        let p12 = mid(p1, p2);
        let p23 = mid(p2, p3);
        let p012 = mid(p01, p12);
        let p123 = mid(p12, p23);
        let p0123 = mid(p012, p123);
        self.cubic(p0, p01, p012, p0123, depth + 1);
        self.cubic(p0123, p123, p23, p3, depth + 1);
    }
}

#[inline]
fn mid(a: (f32, f32), b: (f32, f32)) -> (f32, f32) {
    (0.5 * (a.0 + b.0), 0.5 * (a.1 + b.1))
}

impl OutlineSink for InterceptPen<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        if self.open {
            self.seg(self.cur, self.start);
        }
        let p = self.pt(x, y);
        self.start = p;
        self.cur = p;
        self.open = true;
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let p = self.pt(x, y);
        self.seg(self.cur, p);
        self.cur = p;
    }

    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        let c = self.pt(cx, cy);
        let p = self.pt(x, y);
        self.quad(self.cur, c, p, 0);
        self.cur = p;
    }

    fn curve_to(&mut self, c1x: f32, c1y: f32, c2x: f32, c2y: f32, x: f32, y: f32) {
        let c1 = self.pt(c1x, c1y);
        let c2 = self.pt(c2x, c2y);
        let p = self.pt(x, y);
        self.cubic(self.cur, c1, c2, p, 0);
        self.cur = p;
    }

    fn close(&mut self) {
        if self.open {
            self.seg(self.cur, self.start);
            self.cur = self.start;
            self.open = false;
        }
    }
}

rune_core::tls::thread_local! {
    static SKIP_INK_CACHE: RefCell<Option<SkipInkCache>> = const { RefCell::new(None) };
    static SKIP_INK_HOOKS: Cell<bool> = const { Cell::new(false) };
}

#[cfg(test)]
rune_core::tls::thread_local! {
    static OUTLINE_EVALS: Cell<usize> = const { Cell::new(0) };
}

/// Drops this thread's cached glyph-outline intercepts and face metadata.
pub(crate) fn clear_cache() {
    let evicted = SKIP_INK_CACHE
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten();
    drop(evicted);
}

#[cold]
#[inline(never)]
fn register_hooks() {
    register_thread_trim_hook(clear_cache);
    register_thread_rest_hook(clear_cache);
}

#[cfg(test)]
pub(crate) fn take_outline_evals() -> usize {
    OUTLINE_EVALS.with(|c| c.replace(0))
}

#[cfg(test)]
pub(crate) fn cache_len_for_test() -> usize {
    SKIP_INK_CACHE
        .try_with(|cell| cell.borrow().as_ref().map_or(0, |c| c.intercepts.len()))
        .unwrap_or(0)
}

#[allow(clippy::too_many_arguments)]
fn collect_gaps(
    cache: &mut SkipInkCache,
    line: &LineView<'_>,
    origin: [f32; 2],
    x0: f32,
    x1: f32,
    line_y: f32,
    line_h: f32,
    pad: f32,
    gaps: &mut SmallVec<(f32, f32), 8>,
) {
    let inset = if line_h > LIGHT_TOUCH_PX * 2.0 { LIGHT_TOUCH_PX } else { line_h * 0.5 };
    let band_top = line_y + inset;
    let band_bot = line_y + line_h - inset;

    for item in line.items() {
        let PositionedItem::GlyphRun(gr) = item else { continue };
        let font_size = gr.font_size();
        if is_hidden_size(font_size) || !font_size.is_finite() || font_size <= 0.0 || font_size > 1e5 {
            continue;
        }
        let run = gr.run();
        if (run.raw().flags & (RUN_FLAG_IS_EMOJI | RUN_FLAG_IS_CJK)) != 0 {
            continue;
        }
        let margin = font_size + pad;
        let run_x0 = origin[0] + gr.offset();
        let run_x1 = run_x0 + gr.advance();
        if run_x1 + margin <= x0 || run_x0 - margin >= x1 {
            continue;
        }

        let Some(sf) = run.try_face() else { continue };
        let font_id = sf.blob.id();
        let font_index = sf.index;
        let data = sf.blob.data();
        if data.is_empty() {
            continue;
        }
        let mut parsed: Option<FontRef<'_>> = None;
        let meta = cache.face_meta(font_id, font_index, data, &mut parsed);
        if meta.skip_face {
            continue;
        }

        let raw_coords = run.normalized_coords();
        let coords_key = raw_coords
            .iter()
            .fold(0u64, |h, &c| h.wrapping_mul(31).wrapping_add(u64::from(c as u16)));
        let mut flags = 0u16;
        if sf.synthesis.skew().is_some() {
            flags |= FLAG_SKEW;
        }
        if gr.synth_bold() {
            flags |= FLAG_BOLD;
        }
        let size_q = (font_size * 64.0).round() as i32;
        let shift_x = gr.mono_shift_px();
        let base_y = origin[1] + gr.baseline();

        let mut glyphs = gr.positioned_glyphs();
        while let Some((rel, g)) = glyphs.next_with_pen() {
            let Ok(gid) = u16::try_from(g.id) else { continue };
            if gid == 0 || meta.is_no_skip_glyph(gid) {
                continue;
            }
            let pen_x = origin[0] + rel + g.x + shift_x;
            if pen_x + g.advance.max(0.0) + margin <= x0 || pen_x - margin >= x1 {
                continue;
            }
            let pen_y = base_y + g.y;
            let y_lo = pen_y - band_bot;
            let y_hi = pen_y - band_top;
            if !y_lo.is_finite() || !y_hi.is_finite() || y_lo.abs() > 1e6 || y_hi.abs() > 1e6 {
                continue;
            }
            let key = InterceptKey {
                font_id,
                coords_key,
                font_index,
                size_q,
                y_lo_q: (y_lo * 16.0).round() as i32,
                y_hi_q: (y_hi * 16.0).round() as i32,
                glyph_id: gid,
                flags,
            };
            cache.push_glyph_gaps(key, data, &mut parsed, meta.upem, font_size, raw_coords, pen_x, pad, x0, x1, gaps);
        }
    }
}

/// Calls `emit(seg_x0, seg_x1)` for each surviving horizontal sub-segment of a decoration stroke
/// spanning `x0..x1` and vertical band `line_y..line_y + line_h` (all in device px, with `line`'s
/// layout top-left at `origin`), breaking around intersecting glyph ink.
///
/// `stroke_h` is the stroke thickness in device px used to size the gap padding (equal to `line_h`
/// for solid/double/dotted/dashed strokes, and the wave's stroke thickness for wavy lines).
#[allow(clippy::too_many_arguments)]
#[doc(hidden)]
pub fn for_each_skip_ink_segment(
    line: &LineView<'_>,
    origin: [f32; 2],
    x0: f32,
    x1: f32,
    line_y: f32,
    line_h: f32,
    stroke_h: f32,
    scale: f32,
    mut emit: impl FnMut(f32, f32),
) {
    if !(x1 > x0)
        || !x0.is_finite()
        || !x1.is_finite()
        || !line_y.is_finite()
        || !line_h.is_finite()
        || line_h <= 0.0
    {
        emit(x0, x1);
        return;
    }
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let pad = if stroke_h.is_finite() { stroke_h.clamp(0.0, MAX_PAD_PT * s.max(1.0)) } else { 0.0 };

    if !SKIP_INK_HOOKS.try_with(|f| f.replace(true)).unwrap_or(true) {
        register_hooks();
    }
    let mut gaps: SmallVec<(f32, f32), 8> = SmallVec::new();
    let used_tls = SKIP_INK_CACHE
        .try_with(|cell| {
            let Ok(mut slot) = cell.try_borrow_mut() else { return false };
            let cache = slot.get_or_insert_with(SkipInkCache::default);
            collect_gaps(cache, line, origin, x0, x1, line_y, line_h, pad, &mut gaps);
            true
        })
        .unwrap_or(false);
    if !used_tls {
        let mut fallback = SkipInkCache::default();
        collect_gaps(&mut fallback, line, origin, x0, x1, line_y, line_h, pad, &mut gaps);
    }

    if gaps.is_empty() {
        emit(x0, x1);
        return;
    }
    emit_without_gaps(x0, x1, pad, gaps.as_mut_slice(), &mut emit);
}

fn emit_without_gaps(
    x0: f32,
    x1: f32,
    pad: f32,
    gaps: &mut [(f32, f32)],
    emit: &mut dyn FnMut(f32, f32),
) {
    if gaps.len() > 1 {
        rune_core::sort::small_sort_unstable_by(gaps, |a, b| a.0.total_cmp(&b.0).is_lt());
    }
    let min_piece = 1.0_f32.max(pad * 0.5);
    let mut cursor = x0;
    for &(g0, g1) in gaps.iter() {
        if g0 > cursor && g0 - cursor >= min_piece {
            emit(cursor, g0);
        }
        if g1 > cursor {
            cursor = g1;
        }
    }
    if x1 - cursor >= min_piece {
        emit(cursor, x1);
    }
}

#[cfg(test)]
#[path = "skip_ink_tests.rs"]
mod tests;
