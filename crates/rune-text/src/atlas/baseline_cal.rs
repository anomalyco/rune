//! Opt-in, paint-only vertical baseline calibration per `(face, variation, script)`.
//!
//! Shifts each shaped run's painted baseline so fixed reference glyphs for its script (such as
//! `H`/`E`/`I` for Latin or `国`/`國`/`永`/`中` for Han) centre optically on the line box
//! midpoint `(block_min_coord + block_max_coord) / 2`. Because calibration targets the line box
//! midpoint directly rather than the fallback face's own ascent/descent asymmetry, fallback runs
//! (such as CJK glyphs in a Latin-primary label) are free of the primary font's metric bias, and
//! because it probes fixed reference glyphs rather than the live string, labels stay steady as
//! their text changes without altering layout.

use std::cell::RefCell;
use std::collections::VecDeque;

use rune_core::fx::FxHashMap;
use rune_font::{F2Dot14, FontRef, GlyphScratch, OutlineSink};

use crate::atlas::place::Face;
use crate::engine::shaped::{RUN_FLAG_IS_EMOJI, RUN_FLAG_SCRIPT_MASK, RUN_FLAG_SCRIPT_SHIFT};
use crate::{GlyphRunView, LineView, PositionedItem, is_hidden_size};

/// Maximum cached `(face, variation, script)` optical centres per thread.
const MAX_ENTRIES: usize = 256;
/// Byte budget for cached entries (key + value + queue slot).
const MAX_BYTES: usize = 16 * 1024;
const ENTRY_BYTES: usize = size_of::<CalKey>() + size_of::<Option<f32>>() + size_of::<CalKey>();

/// Coarse script bucket packed into bits `4..8` of [`crate::engine::shaped::ShapedRun::flags`].
///
/// `Latin` is `0` so ASCII and UI-punctuation fast paths keep identical `flags` to the full
/// shaper without extra work.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub(crate) enum ScriptClass {
    Latin = 0,
    Han = 1,
    Kana = 2,
    Hangul = 3,
    Cyrillic = 4,
    Greek = 5,
    Hebrew = 6,
    Arabic = 7,
    Devanagari = 8,
    Thai = 9,
    Other = 10,
}

impl ScriptClass {
    /// Maps an ISO 15924 4-byte script tag (plus whether a `Zyyy` run carries CJK common chars)
    /// to its calibration bucket.
    #[inline]
    pub(crate) const fn from_iso15924(tag: &[u8; 4], is_cjk_common: bool) -> Self {
        match tag {
            b"Latn" | b"Latf" | b"Latg" | b"Zinh" | b"Zzzz" => Self::Latin,
            b"Zyyy" => {
                if is_cjk_common {
                    Self::Han
                } else {
                    Self::Latin
                }
            }
            b"Hani" | b"Hans" | b"Hant" | b"Bopo" | b"Yiii" => Self::Han,
            b"Hira" | b"Kana" | b"Hrkt" => Self::Kana,
            b"Hang" | b"Jamo" => Self::Hangul,
            b"Cyrl" | b"Cyrs" => Self::Cyrillic,
            b"Grek" => Self::Greek,
            b"Hebr" => Self::Hebrew,
            b"Arab" | b"Aran" => Self::Arabic,
            b"Deva" => Self::Devanagari,
            b"Thai" => Self::Thai,
            _ => Self::Other,
        }
    }

    #[inline]
    pub(crate) const fn to_run_flag_bits(self) -> u16 {
        (self as u16) << RUN_FLAG_SCRIPT_SHIFT
    }

    #[inline]
    pub(crate) const fn from_run_flags(flags: u16) -> Self {
        match (flags & RUN_FLAG_SCRIPT_MASK) >> RUN_FLAG_SCRIPT_SHIFT {
            0 => Self::Latin,
            1 => Self::Han,
            2 => Self::Kana,
            3 => Self::Hangul,
            4 => Self::Cyrillic,
            5 => Self::Greek,
            6 => Self::Hebrew,
            7 => Self::Arabic,
            8 => Self::Devanagari,
            9 => Self::Thai,
            _ => Self::Other,
        }
    }

    /// Primary and fallback fixed reference glyphs for this script.
    const fn reference_glyphs(self) -> (&'static [char], &'static [char]) {
        match self {
            Self::Latin => (&['H', 'E', 'I'], &['X', 'M', '0']),
            Self::Han => (&['国', '國', '永', '中'], &['漢', '汉', '田', '回']),
            Self::Kana => (&['あ', 'ア', 'エ', 'ロ'], &['永', '中']),
            Self::Hangul => (&['한', '가', '글', '국'], &[]),
            Self::Cyrillic => (&['Н', 'П', 'Е', 'И'], &[]),
            Self::Greek => (&['Η', 'Π', 'Ε', 'Ι'], &[]),
            Self::Hebrew => (&['ח', 'ה', 'מ', 'ב'], &[]),
            Self::Arabic => (&['ا', 'ك', 'د', 'ه'], &[]),
            Self::Devanagari => (&['क', 'म', 'न', 'प'], &[]),
            Self::Thai => (&['ก', 'ม', 'น', 'บ'], &[]),
            Self::Other => (&[], &[]),
        }
    }

    #[inline]
    const fn uses_cap_height_fallback(self) -> bool {
        matches!(self, Self::Latin | Self::Cyrillic | Self::Greek)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct CalKey {
    blob_id: u64,
    coords_key: u64,
    face_index: u32,
    script: ScriptClass,
}

/// Bounded FIFO cache of normalized (em-unit, Y-up) optical centres above the baseline.
/// Allocates zero bytes until the first calibrated text element paints.
#[derive(Default)]
struct CalCache {
    last: Option<(CalKey, Option<f32>)>,
    entries: FxHashMap<CalKey, Option<f32>>,
    order: VecDeque<CalKey>,
}

impl CalCache {
    #[inline]
    fn get(&mut self, key: CalKey) -> Option<Option<f32>> {
        if let Some((k, v)) = self.last
            && k == key
        {
            return Some(v);
        }
        let &v = self.entries.get(&key)?;
        self.last = Some((key, v));
        Some(v)
    }

    fn insert(&mut self, key: CalKey, value: Option<f32>) {
        if self.entries.insert(key, value).is_none() {
            self.order.push_back(key);
        }
        while self.entries.len() > MAX_ENTRIES || self.entries.len() * ENTRY_BYTES > MAX_BYTES {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.entries.remove(&oldest);
            if self.last.is_some_and(|(k, _)| k == oldest) {
                self.last = None;
            }
        }
        self.last = Some((key, value));
    }

    fn clear(&mut self) {
        self.last = None;
        self.entries = FxHashMap::default();
        self.order = VecDeque::new();
    }
}

rune_core::tls::thread_local! {
    static CACHE: RefCell<CalCache> = RefCell::new(CalCache::default());
}

/// Drops this thread's cached baseline calibration entries on idle rest or teardown.
pub(crate) fn clear_cache() {
    CACHE
        .try_with(|cell| {
            if let Ok(mut c) = cell.try_borrow_mut() {
                c.clear();
            }
        })
        .ok();
}

/// Exact tight vertical outline bounds (Y-up, in scaled em units), including quadratic and cubic
/// Bezier extrema so curved reference glyphs are not biased by off-curve control points.
struct YBoundsPen {
    y_min: f32,
    y_max: f32,
    cur_y: f32,
    any: bool,
}

impl YBoundsPen {
    const fn new() -> Self {
        Self { y_min: f32::INFINITY, y_max: f32::NEG_INFINITY, cur_y: 0.0, any: false }
    }

    #[inline]
    fn add(&mut self, y: f32) {
        if y.is_finite() {
            self.y_min = self.y_min.min(y);
            self.y_max = self.y_max.max(y);
            self.any = true;
        }
    }

    fn midpoint(self) -> Option<f32> {
        (self.any && self.y_max > self.y_min).then_some(0.5 * (self.y_min + self.y_max))
    }
}

impl OutlineSink for YBoundsPen {
    fn move_to(&mut self, _x: f32, y: f32) {
        self.add(y);
        self.cur_y = y;
    }

    fn line_to(&mut self, _x: f32, y: f32) {
        self.add(y);
        self.cur_y = y;
    }

    fn quad_to(&mut self, _cx: f32, cy: f32, _x: f32, y: f32) {
        let y0 = self.cur_y;
        self.add(y);
        let denom = y0 - 2.0 * cy + y;
        if denom.abs() > 1e-12 {
            let t = (y0 - cy) / denom;
            if t > 0.0 && t < 1.0 {
                let mt = 1.0 - t;
                self.add(mt * mt * y0 + 2.0 * mt * t * cy + t * t * y);
            }
        }
        self.cur_y = y;
    }

    fn curve_to(&mut self, _c0x: f32, cy0: f32, _c1x: f32, cy1: f32, _x: f32, y: f32) {
        let y0 = self.cur_y;
        self.add(y);
        let a = -y0 + 3.0 * cy0 - 3.0 * cy1 + y;
        let b = 2.0 * (y0 - 2.0 * cy0 + cy1);
        let c = cy0 - y0;
        let mut eval = |t: f32| {
            if t > 0.0 && t < 1.0 {
                let mt = 1.0 - t;
                let mt2 = mt * mt;
                let t2 = t * t;
                self.add(mt2 * mt * y0 + 3.0 * mt2 * t * cy0 + 3.0 * mt * t2 * cy1 + t2 * t * y);
            }
        };
        if a.abs() > 1e-12 {
            let disc = b * b - 4.0 * a * c;
            if disc >= 0.0 {
                let s = disc.sqrt();
                let inv = 0.5 / a;
                eval((-b - s) * inv);
                eval((-b + s) * inv);
            }
        } else if b.abs() > 1e-12 {
            eval(-c / b);
        }
        self.cur_y = y;
    }

    fn close(&mut self) {}
}

fn average_glyph_midpoint(
    font: &FontRef<'_>,
    cmap: &rune_font::Cmap<'_>,
    chars: &[char],
    location: &[F2Dot14],
    inv_upem: f32,
    scratch: &mut GlyphScratch,
) -> Option<f32> {
    let mut sum = 0.0_f32;
    let mut count = 0_u32;
    for &ch in chars {
        let Some(gid) = cmap.map(ch) else { continue };
        if gid.to_u16() == 0 {
            continue;
        }
        let mut pen = YBoundsPen::new();
        if font.outline_glyph_scaled(gid, location, inv_upem, scratch, &mut pen).is_ok()
            && let Some(mid) = pen.midpoint()
        {
            sum += mid;
            count += 1;
        }
    }
    (count > 0).then_some(sum / count as f32)
}

fn average_hvgl_midpoint(
    blob: &crate::fonts::blob::FontBlob,
    face_index: u32,
    font: &FontRef<'_>,
    cmap: &rune_font::Cmap<'_>,
    coords: &[i16],
    chars: &[char],
) -> Option<f32> {
    let mut gids = [0u16; 4];
    let mut n = 0usize;
    for &ch in chars {
        if n == gids.len() {
            break;
        }
        if let Some(gid) = cmap.map(ch)
            && gid.to_u16() != 0
        {
            gids[n] = gid.to_u16();
            n += 1;
        }
    }
    if n == 0 {
        return None;
    }
    crate::raster::apple_hvgl::average_glyph_y_midpoint_em(blob, face_index, font, coords, &gids[..n])
}

#[cold]
#[inline(never)]
fn probe_center_em(
    blob: &crate::fonts::blob::FontBlob,
    face_index: u32,
    coords: &[i16],
    script: ScriptClass,
) -> Option<f32> {
    let bytes: &[u8] = blob.as_ref();
    if crate::fonts::WEB_PLATFORM_TEXT || bytes.is_empty() || script == ScriptClass::Other {
        return None;
    }
    let font = FontRef::from_index(bytes, face_index).ok()?;
    let upem = f32::from(font.head().ok()?.units_per_em);
    if !(upem.is_finite() && upem > 0.0) {
        return None;
    }
    let inv_upem = 1.0 / upem;
    let (primary, fallback) = script.reference_glyphs();
    let mid = if let Ok(cmap) = font.cmap() {
        if crate::raster::apple_hvgl::is_hvgl_only(&font) {
            average_hvgl_midpoint(blob, face_index, &font, &cmap, coords, primary).or_else(|| {
                (!fallback.is_empty())
                    .then(|| average_hvgl_midpoint(blob, face_index, &font, &cmap, coords, fallback))
                    .flatten()
            })
        } else {
            let location: Vec<F2Dot14> = coords.iter().map(|&c| F2Dot14::from_raw(c)).collect();
            let mut scratch = GlyphScratch::new();
            average_glyph_midpoint(&font, &cmap, primary, &location, inv_upem, &mut scratch)
                .or_else(|| {
                    (!fallback.is_empty())
                        .then(|| {
                            average_glyph_midpoint(
                                &font, &cmap, fallback, &location, inv_upem, &mut scratch,
                            )
                        })
                        .flatten()
                })
        }
    } else {
        None
    }
    .or_else(|| {
        if !script.uses_cap_height_fallback() {
            return None;
        }
        let cap = font.os2().ok()?.s_cap_height?;
        (cap > 0).then_some(0.5 * f32::from(cap) * inv_upem)
    })?;
    (mid.is_finite() && (-0.5..=1.5).contains(&mid)).then_some(mid)
}

fn cached_center_em(
    blob: &crate::fonts::blob::FontBlob,
    face_index: u32,
    coords_key: u64,
    coords: &[i16],
    script: ScriptClass,
) -> Option<f32> {
    if script == ScriptClass::Other {
        return None;
    }
    let key = CalKey { blob_id: blob.id(), coords_key, face_index, script };
    if let Some(hit) = CACHE.with_borrow_mut(|c| c.get(key)) {
        return hit;
    }
    let value = probe_center_em(blob, face_index, coords, script);
    CACHE.with_borrow_mut(|c| c.insert(key, value));
    value
}

#[allow(clippy::too_many_arguments)]
fn run_shift_opt(
    line_mid: f32,
    line_baseline: f32,
    glyph_run: &GlyphRunView<'_>,
    blob: &crate::fonts::blob::FontBlob,
    face_index: u32,
    coords_key: u64,
    coords: &[i16],
    font_size: f32,
) -> Option<f32> {
    if crate::fonts::WEB_PLATFORM_TEXT
        || !font_size.is_finite()
        || font_size <= 0.0
        || glyph_run.is_line_edge_aligned()
    {
        return None;
    }
    let flags = glyph_run.run().raw().flags;
    if (flags & RUN_FLAG_IS_EMOJI) != 0 {
        return None;
    }
    let script = ScriptClass::from_run_flags(flags);
    let center_em = cached_center_em(blob, face_index, coords_key, coords, script)?;
    // Shift relative to the line's resting baseline (not `glyph_run.baseline()`) so explicit
    // inline `span_baseline_offset` superscripts/subscripts keep their authored offset.
    let shift = (line_mid + center_em * font_size) - line_baseline;
    shift.is_finite().then_some(shift)
}

/// Paint-only baseline shift (layout-local device px, Y-down) for one glyph run on `line`.
#[cold]
#[inline(never)]
pub(crate) fn run_shift(
    line: &LineView<'_>,
    glyph_run: &GlyphRunView<'_>,
    face: &Face,
    coords: &[i16],
) -> f32 {
    let m = line.metrics();
    let line_mid = 0.5 * (m.block_min_coord + m.block_max_coord);
    run_shift_opt(
        line_mid,
        m.baseline,
        glyph_run,
        &face.font.data,
        face.font.index,
        face.coords_key,
        coords,
        face.size,
    )
    .unwrap_or(0.0)
}

/// One shared paint-only baseline shift (layout-local device px, Y-down) for decorations on
/// `line`, weighted by calibrated run advance so underlines, strikethroughs, and overlines follow
/// shifted glyphs while remaining continuous across mixed-script runs.
#[cold]
#[inline(never)]
pub(crate) fn line_shift(line: &LineView<'_>) -> f32 {
    if crate::fonts::WEB_PLATFORM_TEXT {
        return 0.0;
    }
    let m = line.metrics();
    let line_mid = 0.5 * (m.block_min_coord + m.block_max_coord);
    let mut weighted = 0.0_f32;
    let mut total_w = 0.0_f32;
    let mut first = None;
    for item in line.items() {
        let PositionedItem::GlyphRun(gr) = item else { continue };
        let run = gr.run();
        let font_size = run.font_size();
        if is_hidden_size(font_size) {
            continue;
        }
        let Some(sf) = run.try_face() else { continue };
        let coords = run.normalized_coords();
        let coords_key =
            coords.iter().fold(0u64, |h, &c| h.wrapping_mul(31).wrapping_add(u64::from(c as u16)));
        let Some(shift) = run_shift_opt(
            line_mid,
            m.baseline,
            &gr,
            &sf.blob,
            sf.index,
            coords_key,
            coords,
            font_size,
        ) else {
            continue;
        };
        if first.is_none() {
            first = Some(shift);
        }
        let w = gr.advance();
        if w.is_finite() && w > 0.0 {
            weighted += shift * w;
            total_w += w;
        }
    }
    if total_w > 0.0 {
        let avg = weighted / total_w;
        if avg.is_finite() { avg } else { 0.0 }
    } else {
        first.unwrap_or(0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Span, TextDecoration, TextSystem};
    use rune_core::color::Color;
    use rune_core::tok::TextStyle;

    const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");

    #[test]
    fn script_class_preserves_zero_for_latin_and_common() {
        for tag in [b"Latn", b"Latf", b"Latg", b"Zyyy", b"Zinh", b"Zzzz"] {
            let cls = ScriptClass::from_iso15924(tag, false);
            assert_eq!(cls, ScriptClass::Latin);
            assert_eq!(cls.to_run_flag_bits(), 0);
        }
        assert_eq!(ScriptClass::from_iso15924(b"Zyyy", true), ScriptClass::Han);
        for (tag, want) in [
            (b"Hani", ScriptClass::Han),
            (b"Hans", ScriptClass::Han),
            (b"Hant", ScriptClass::Han),
            (b"Hira", ScriptClass::Kana),
            (b"Kana", ScriptClass::Kana),
            (b"Hang", ScriptClass::Hangul),
            (b"Cyrl", ScriptClass::Cyrillic),
            (b"Grek", ScriptClass::Greek),
            (b"Hebr", ScriptClass::Hebrew),
            (b"Arab", ScriptClass::Arabic),
            (b"Deva", ScriptClass::Devanagari),
            (b"Thai", ScriptClass::Thai),
            (b"Geor", ScriptClass::Other),
        ] {
            let cls = ScriptClass::from_iso15924(tag, false);
            assert_eq!(cls, want);
            assert_eq!(ScriptClass::from_run_flags(cls.to_run_flag_bits() | 0x0f), want);
        }
    }

    #[test]
    fn y_bounds_pen_uses_exact_bezier_extrema() {
        let mut q = YBoundsPen::new();
        q.move_to(0.0, 0.0);
        q.quad_to(0.5, 1.0, 1.0, 0.0);
        // True peak of quadratic (0, 1, 0) is 0.5 at t = 0.5, so midpoint is 0.25 (not 0.5).
        assert!((q.midpoint().unwrap() - 0.25).abs() < 1e-5);

        let mut c = YBoundsPen::new();
        c.move_to(0.0, 0.0);
        c.curve_to(0.3, 1.0, 0.7, 1.0, 1.0, 0.0);
        // True peak of cubic (0, 1, 1, 0) is 0.75 at t = 0.5, so midpoint is 0.375 (not 0.5).
        assert!((c.midpoint().unwrap() - 0.375).abs() < 1e-5);
    }

    #[test]
    fn cache_is_bounded_and_clearable() {
        clear_cache();
        CACHE.with_borrow_mut(|c| {
            for i in 0..(MAX_ENTRIES as u64 + 64) {
                c.insert(
                    CalKey { blob_id: i, coords_key: 0, face_index: 0, script: ScriptClass::Latin },
                    Some(0.35),
                );
            }
            assert!(c.entries.len() <= MAX_ENTRIES);
            assert!(c.entries.len() * ENTRY_BYTES <= MAX_BYTES);
        });
        clear_cache();
        CACHE.with_borrow_mut(|c| {
            assert!(c.entries.is_empty());
            assert!(c.last.is_none());
        });
    }

    #[test]
    fn shift_is_text_independent_and_centres_reference_glyph() {
        let mut ts = TextSystem::new(&[INTER], ("Inter", "Inter"));
        let style = TextStyle::new(20.0, 400.0).lh(40.0);
        let scale = 2.0;
        let mut shifts = Vec::new();
        for sample in ["Save", "Copy", "mm", "H", "pgq"] {
            let layout = ts.layout_rich(sample, &[], style, scale, None);
            let line = layout.get(0).unwrap();
            let gr = line.glyph_runs().next().unwrap();
            let mut coords = Vec::new();
            let face = crate::atlas::glyph_emit::face_of(&gr, &mut coords);
            shifts.push(run_shift(&line, &gr, &face, &coords));
        }
        for s in &shifts[1..] {
            assert_eq!(s.to_bits(), shifts[0].to_bits(), "shift must not depend on label text");
        }

        let h_layout = ts.layout_rich("H", &[], style, scale, None);
        let line = h_layout.get(0).unwrap();
        let m = line.metrics();
        let line_mid = 0.5 * (m.block_min_coord + m.block_max_coord);
        let inter_blob = crate::fonts::blob::FontBlob::from_static(INTER);
        let center_em = probe_center_em(&inter_blob, 0, &[], ScriptClass::Latin).unwrap();
        let new_base = m.baseline + shifts[0];
        assert!(((new_base - center_em * 20.0 * scale) - line_mid).abs() < 1e-4);

        // `emit_key*` separates calibrated and uncalibrated quads and restores cleanly.
        let (k0, kg0, ka0) = (ts.emit_key(), ts.emit_key_global(), ts.emit_key_alpha_atlas());
        ts.set_calibrate_baseline(true);
        assert_ne!(ts.emit_key(), k0);
        assert_ne!(ts.emit_key_global(), kg0);
        assert_ne!(ts.emit_key_alpha_atlas(), ka0);
        ts.set_calibrate_baseline(false);
        assert_eq!((ts.emit_key(), ts.emit_key_global(), ts.emit_key_alpha_atlas()), (k0, kg0, ka0));

        // Cached and direct glyph emission match bit-for-bit when calibrated.
        ts.set_calibrate_baseline(true);
        let mut direct = Vec::new();
        let mut cached = Vec::new();
        let all = f32::NEG_INFINITY..f32::INFINITY;
        ts.glyphs_in_band(&h_layout, [0.0, 0.0], 1.0, false, all.clone(), &mut direct);
        ts.glyphs_in_band_cached(&h_layout, [0.0, 0.0], 1.0, false, all, &mut cached);
        ts.set_calibrate_baseline(false);
        assert_eq!(direct.len(), cached.len());
        for (a, b) in direct.iter().zip(&cached) {
            assert_eq!(a.rect.map(f32::to_bits), b.rect.map(f32::to_bits));
        }
    }

    #[test]
    fn decorations_follow_line_shift_and_stay_continuous() {
        let mut ts = TextSystem::new(&[INTER], ("Inter", "Inter"));
        let style = TextStyle::new(24.0, 400.0).lh(48.0);
        let scale = 2.0;
        let src = "Save now";
        let spans = [Span::new(0, 4).underline(Color::WHITE), Span::new(4, src.len()).underline(Color::WHITE)];
        let layout = ts.layout_rich(src, &spans, style, scale, None);
        let shift = line_shift(&layout.get(0).unwrap());

        let decos = [TextDecoration::underline(0..src.len())];
        let mut base_styled = Vec::new();
        let mut cal_styled = Vec::new();
        let mut base_span = Vec::new();
        let mut cal_span = Vec::new();
        let mut base_strike = Vec::new();
        let mut cal_strike = Vec::new();

        ts.styled_decorations(&layout, &[], &decos, Color::WHITE, scale, [0.0, 0.0], &mut base_styled);
        ts.decorations(&layout, &spans, scale, [0.0, 0.0], &mut base_span);
        ts.strike_decorations(&layout, &[], &[(0, src.len() as u32, Some(Color::WHITE))], Color::WHITE, scale, [0.0, 0.0], &mut base_strike);

        ts.set_calibrate_baseline(true);
        ts.styled_decorations(&layout, &[], &decos, Color::WHITE, scale, [0.0, 0.0], &mut cal_styled);
        ts.decorations(&layout, &spans, scale, [0.0, 0.0], &mut cal_span);
        ts.strike_decorations(&layout, &[], &[(0, src.len() as u32, Some(Color::WHITE))], Color::WHITE, scale, [0.0, 0.0], &mut cal_strike);
        ts.set_calibrate_baseline(false);

        assert!(!cal_styled.is_empty() && !cal_span.is_empty() && !cal_strike.is_empty());
        let expected_dy = shift;
        assert!(((cal_styled[0].rect[1] - base_styled[0].rect[1]) - expected_dy).abs() <= 1.0);
        assert!(((cal_strike[0].rect[1] - base_strike[0].rect[1]) - expected_dy).abs() <= 1.0);
        let first_y = cal_span[0].rect[1];
        for d in &cal_span {
            assert_eq!(d.rect[1].to_bits(), first_y.to_bits(), "span underlines must stay continuous");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_cjk_fallback_ignores_primary_font_metric_bias() {
        let mut ts = TextSystem::default();
        let scale = 2.0;
        use rune_core::tok::Family;
        let avenir = TextStyle::new(16.0, 400.0).lh(40.0).family(Family::Named("Avenir Next"));
        let verdana = TextStyle::new(16.0, 400.0).lh(40.0).family(Family::Named("Verdana"));

        let la = ts.layout_rich("保存", &[], avenir, scale, None);
        let lv = ts.layout_rich("保存", &[], verdana, scale, None);
        let (line_a, line_v) = (la.get(0).unwrap(), lv.get(0).unwrap());
        let (gr_a, gr_v) = (line_a.glyph_runs().next().unwrap(), line_v.glyph_runs().next().unwrap());
        let (mut ca, mut cv) = (Vec::new(), Vec::new());
        let (fa, fv) = (
            crate::atlas::glyph_emit::face_of(&gr_a, &mut ca),
            crate::atlas::glyph_emit::face_of(&gr_v, &mut cv),
        );
        // Only assert exact parity when both resolved to the same CJK fallback face.
        if fa.font.data.id() == fv.font.data.id() && fa.font.index == fv.font.index {
            let probed = probe_center_em(&fa.font.data, fa.font.index, &ca, ScriptClass::Han);
            assert!(probed.is_some(), "expected Han optical centre for CJK fallback face (including hvgl)");
            let new_a = line_a.metrics().baseline + run_shift(&line_a, &gr_a, &fa, &ca);
            let new_v = line_v.metrics().baseline + run_shift(&line_v, &gr_v, &fv, &cv);
            assert!((new_a - new_v).abs() < 1e-3, "fallback baseline diverged: {new_a} vs {new_v}");
        }

        // Mixed Latin + Han keeps a single continuous underline y.
        let mixed = "Save 保存";
        let lm = ts.layout_rich(mixed, &[], avenir, scale, None);
        let mut out = Vec::new();
        ts.set_calibrate_baseline(true);
        ts.styled_decorations(
            &lm,
            &[],
            &[TextDecoration::underline(0..mixed.len())],
            Color::WHITE,
            scale,
            [0.0, 0.0],
            &mut out,
        );
        ts.set_calibrate_baseline(false);
        assert!(!out.is_empty());
        let y0 = out[0].rect[1];
        for d in &out {
            assert_eq!(d.rect[1].to_bits(), y0.to_bits());
        }
    }
}
