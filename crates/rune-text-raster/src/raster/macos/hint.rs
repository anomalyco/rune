//! CoreGraphics' small-size y autohinter. It isn't TrueType bytecode: at integer ppem 7–18,
//! with an axis-aligned isotropic em matrix and zero vertical phase, it maps every control
//! point's y through a piecewise-linear transform that snaps the x-height ('o' top) and cap
//! height ('X' top) to whole pixels. It runs after dilation and before flattening.

use rune_font::{F2Dot14, FontRef, GlyphId, GlyphScratch, OutlineSink, name_id, tags};

/// Unscaled font-unit metrics. `x_height` and `cap_height` are the bounding-box tops of 'o'
/// and 'X', not the OS/2 fields; `max_y` is the font bounding box's top; `stem_height` is the
/// descriptor's stemH (0 for TrueType).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HintMetrics {
    pub upem: f64,
    pub x_height: f64,
    pub cap_height: f64,
    pub max_y: f64,
    pub stem_height: f64,
}

/// `[-d, a, b, B, c, C, e, E, l, m, u]` in the spec's names.
#[derive(Clone, Copy, Debug)]
pub struct HintTransform {
    pub values: [f64; 11],
}

impl HintTransform {
    pub fn apply(&self, y: f64) -> f64 {
        let v = self.values;
        if y < v[1] {
            y
        } else if y <= v[2] {
            (y - v[1]).mul_add(v[8], v[1])
        } else if y <= v[4] {
            (y - v[2]).mul_add(v[9], v[3])
        } else if y <= v[6] {
            y + (v[5] - v[4])
        } else {
            (y - v[6]).mul_add(v[10], v[7])
        }
    }
}

/// Integer ppem 7 through 18.
pub fn eligible(ppem: f64) -> bool {
    (7.0..=18.0).contains(&ppem) && ppem.fract() == 0.0
}

fn eval(m: HintMetrics, scale: f64, d: f64, x_target: f64, cap_target: f64) -> HintTransform {
    let stem = (if m.stem_height == 0.0 { m.cap_height } else { m.stem_height })
        .min(m.x_height * 0.333)
        .min((m.cap_height - m.x_height) * 0.5)
        * scale;
    let lo = stem + d;
    let x = m.x_height.mul_add(scale, d);
    let xt = x_target - d;
    let cap = m.cap_height.mul_add(scale, d);
    let mut ct = cap_target - d;
    let middle = m.cap_height * scale - stem - d;
    let mut mt = (-2.0f64).mul_add(d, ct - stem);
    let top = m.max_y.mul_add(scale, d);
    let slope = |a: f64, b: f64| if b == 0.0 { 0.0 } else { a / b };
    let s1 = slope(xt - lo, x - lo);
    let mut s2 = slope(mt - xt, middle - x);
    let mut s3 = slope(top - ct, top - cap);
    // A cap height that would squash the middle band isn't snapped.
    if s2 < 0.75 || s2 - s1 > 0.3 {
        ct = cap;
        mt = (-2.0f64).mul_add(d, cap - stem);
        s2 = slope(mt - xt, middle - x);
        s3 = 1.0;
    }
    HintTransform { values: [-d, lo, x, xt, middle, mt, cap, ct, s1, s2, s3] }
}

/// The transform for radius `d` at `ppem`, or None when the size or the metrics don't take it.
pub fn autohint(m: HintMetrics, ppem: f64, d: f64) -> Option<HintTransform> {
    if !eligible(ppem)
        || !d.is_finite()
        || !(m.upem.is_finite() && m.upem > 0.0)
        || !m.x_height.is_finite()
        || !m.cap_height.is_finite()
        || !m.max_y.is_finite()
        || !m.stem_height.is_finite()
        || m.x_height == m.cap_height
    {
        return None;
    }
    let scale = ppem / m.upem;
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    // Targets are chosen at a reference radius that doesn't depend on the ink.
    let reference = (ppem * 0.015125).min(0.3);
    let r = |v: f64| (v + 0.5).trunc();
    let mut xt = r(m.x_height.mul_add(scale, 2.0 * reference));
    let mut ct = r(m.cap_height.mul_add(scale, 2.0 * reference));
    let plain_x = r(m.x_height * scale);
    let plain_cap = r(m.cap_height * scale);
    if !(xt.is_finite() && ct.is_finite() && plain_x.is_finite() && plain_cap.is_finite()) {
        return None;
    }
    if plain_x != xt {
        let cost = |x, c| {
            [reference, 0.0].iter().map(|&d| {
                let t = eval(m, scale, d, x, c);
                (t.values[8] - 1.0).abs() + (t.values[9] - 1.0).abs()
            }).sum::<f64>()
        };
        if cost(xt, ct) > cost(plain_x, plain_cap) {
            xt = plain_x;
            ct = plain_cap;
        }
    }
    let t = eval(m, scale, d, xt, ct);
    if !t.values.iter().all(|&v| v.is_finite() && (v as f32).is_finite()) {
        return None;
    }
    if m.x_height / m.cap_height > 0.85 && t.values[9] < 0.33 { None } else { Some(t) }
}

/// Metrics for a TrueType (`glyf`) face from its 'o' and 'X' outlines (at `coords`), `head`
/// and the known descriptor stemH. Other formats return None, so they aren't hinted, and so do
/// faces whose `post` table doesn't name the glyphs 'o' and 'X': CoreGraphics finds them by name,
/// not through `cmap`, and draws a face without them (a subset with `post` format 3, PingFang)
/// unhinted.
struct MaxYPen {
    max_y: f64,
    non_finite: bool,
}

impl MaxYPen {
    #[inline]
    fn push_y(&mut self, y: f32) {
        let y = y as f64;
        if y.is_finite() {
            self.max_y = self.max_y.max(y);
        } else {
            self.non_finite = true;
        }
    }
}

impl OutlineSink for MaxYPen {
    fn move_to(&mut self, _x: f32, y: f32) { self.push_y(y); }
    fn line_to(&mut self, _x: f32, y: f32) { self.push_y(y); }
    fn quad_to(&mut self, _cx0: f32, cy0: f32, _x: f32, y: f32) {
        self.push_y(cy0);
        self.push_y(y);
    }
    fn curve_to(&mut self, _c0x: f32, c0y: f32, _c1x: f32, c1y: f32, _x: f32, y: f32) {
        self.push_y(c0y);
        self.push_y(c1y);
        self.push_y(y);
    }
    fn close(&mut self) {}
}

pub fn truetype_metrics(font: &FontRef<'_>, coords: &[i16]) -> Option<HintMetrics> {
    font.table_data(tags::GLYF)?;
    let head = font.head().ok()?;
    if head.units_per_em == 0 {
        return None;
    }
    let upem = head.units_per_em as f64;
    let max_y = head.y_max as f64;
    let mut stack_loc = [F2Dot14::ZERO; 16];
    let heap_loc: Vec<F2Dot14>;
    let location: &[F2Dot14] = if coords.len() <= stack_loc.len() {
        for (dst, &src) in stack_loc.iter_mut().zip(coords) {
            *dst = F2Dot14::from_raw(src);
        }
        &stack_loc[..coords.len()]
    } else {
        heap_loc = coords.iter().map(|&c| F2Dot14::from_raw(c)).collect();
        &heap_loc
    };
    let mut scratch = GlyphScratch::new();
    let mut top = |name: (u16, &[u8])| {
        let id = post_glyph(font, name)?;
        let mut pen = MaxYPen { max_y: f64::NEG_INFINITY, non_finite: false };
        font.outline_glyph(GlyphId::new(id), location, &mut scratch, &mut pen).ok()?;
        (!pen.non_finite && pen.max_y.is_finite()).then_some(pen.max_y)
    };
    let x_height = top(O)?;
    let cap_height = top(X)?;
    Some(HintMetrics { upem, x_height, cap_height, max_y, stem_height: descriptor_stem_height(font) })
}

/// 'o' and 'X': their indices among the 258 standard Macintosh glyph names, and the names.
const O: (u16, &[u8]) = (82, b"o");
const X: (u16, &[u8]) = (59, b"X");

/// The glyph the `post` table names `name`: format 1 keeps the standard order, format 2 indexes
/// the standard names or its own Pascal strings after the index array. Format 3 names nothing.
fn post_glyph(font: &FontRef<'_>, (standard, name): (u16, &[u8])) -> Option<u16> {
    let post = font.table_data(tags::POST)?;
    let u16_at = |at: usize| post.get(at..at + 2).map(|b| u16::from_be_bytes([b[0], b[1]]));
    match post.get(0..4)? {
        [0, 1, 0, 0] => Some(standard),
        [0, 2, 0, 0] => {
            let count = u16_at(32)? as usize;
            let index_end = 34usize.checked_add(count.checked_mul(2)?)?;
            let index_bytes = post.get(34..index_end)?;
            let indices = index_bytes.as_chunks::<2>().0;
            if let Some(g) = indices.iter().position(|pair| u16::from_be_bytes(*pair) == standard) {
                return Some(g as u16);
            }
            // The font's own names, in order, for indices from 258 up.
            let mut at = index_end;
            let mut k = 0usize;
            let mut found_k = None;
            while let Some(&len) = post.get(at) {
                let next = at + 1 + len as usize;
                let s = post.get(at + 1..next)?;
                if found_k.is_none() && s == name {
                    found_k = Some(k);
                }
                k += 1;
                at = next;
            }
            let target = u16::try_from(258usize.checked_add(found_k?)?).ok()?;
            indices
                .iter()
                .position(|pair| u16::from_be_bytes(*pair) == target)
                .map(|g| g as u16)
        }
        _ => None,
    }
}

/// First macOS major version where San Francisco (`.SFNS*`) draws with `stemH = 0` instead of
/// macOS 15.3's `79`. Measured on macOS 15.3 (`79`) and macOS 27.2.1 (`0`); macOS 26 is unmeasured
/// and follows the newer `0` behaviour (as do non-macOS targets).
pub(in crate::raster::macos) const SFNS_ZERO_STEM_MACOS_MAJOR: u32 = 26;

/// Returns the host macOS major version (`kern.osproductversion`), or `None` off macOS.
#[inline]
fn host_macos_major() -> Option<u32> {
    #[cfg(target_os = "macos")]
    {
        procwatch::os_version().and_then(procwatch::OsVersion::major)
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// The stemH CoreGraphics' font descriptor reports, which moves the hinter's lowest band. It
/// isn't in any SFNT table (`post`, `OS/2` or `cvt `), so these are the measured values for the
/// faces that report a non-zero stemH; other TrueType faces, Inter among them, report 0.
fn descriptor_stem_height(font: &FontRef<'_>) -> f64 {
    descriptor_stem_height_for_os(font, host_macos_major())
}

pub(in crate::raster::macos) fn descriptor_stem_height_for_os(
    font: &FontRef<'_>,
    macos_major: Option<u32>,
) -> f64 {
    let Ok(name) = font.name() else {
        return 0.0;
    };
    let Some(ps) = name.localized_strings(name_id::POSTSCRIPT_NAME).next() else {
        return 0.0;
    };
    // SF Pro (SFNS.ttf) reported 79 on macOS 15.3, but on macOS 27.2.1 CoreText draws it with 0;
    // Helvetica Regular still uses 85. iOS's file names the same design `.SFUI-...`; its stemH is
    // unmeasured, so it reports 0 here.
    if ps.chars().take(5).eq(".SFNS".chars()) {
        if macos_major.is_some_and(|major| major < SFNS_ZERO_STEM_MACOS_MAJOR) {
            79.0
        } else {
            0.0
        }
    } else if ps.chars().eq("Helvetica".chars()) {
        85.0
    } else {
        0.0
    }
}
