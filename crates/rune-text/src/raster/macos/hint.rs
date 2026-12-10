//! CoreGraphics' small-size y autohinter. It isn't TrueType bytecode: at integer ppem 7–18,
//! with an axis-aligned isotropic em matrix and zero vertical phase, it maps every control
//! point's y through a piecewise-linear transform that snaps the x-height ('o' top) and cap
//! height ('X' top) to whole pixels. It runs after dilation and before flattening.

use skrifa::instance::{LocationRef, NormalizedCoord, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::raw::TableProvider;
use skrifa::string::StringId;
use skrifa::{FontRef, GlyphId, MetadataProvider, Tag};

/// Unscaled font-unit metrics. `x_height` and `cap_height` are the bounding-box tops of 'o'
/// and 'X', not the OS/2 fields; `max_y` is the font bounding box's top; `stem_height` is the
/// descriptor's stemH (0 for TrueType).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct HintMetrics {
    pub upem: f64,
    pub x_height: f64,
    pub cap_height: f64,
    pub max_y: f64,
    pub stem_height: f64,
}

/// `[-d, a, b, B, c, C, e, E, l, m, u]` in the spec's names.
#[derive(Clone, Copy, Debug)]
pub(crate) struct HintTransform {
    pub values: [f64; 11],
}

impl HintTransform {
    pub(crate) fn apply(&self, y: f64) -> f64 {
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
pub(crate) fn eligible(ppem: f64) -> bool {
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
pub(crate) fn autohint(m: HintMetrics, ppem: f64, d: f64) -> Option<HintTransform> {
    if !eligible(ppem) || m.x_height == m.cap_height {
        return None;
    }
    let scale = ppem / m.upem;
    // Targets are chosen at a reference radius that doesn't depend on the ink.
    let reference = (ppem * 0.015125).min(0.3);
    let r = |v: f64| (v + 0.5).trunc();
    let mut xt = r(m.x_height.mul_add(scale, 2.0 * reference));
    let mut ct = r(m.cap_height.mul_add(scale, 2.0 * reference));
    let plain_x = r(m.x_height * scale);
    let plain_cap = r(m.cap_height * scale);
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
    if m.x_height / m.cap_height > 0.85 && t.values[9] < 0.33 { None } else { Some(t) }
}

/// Metrics for a TrueType (`glyf`) face from its 'o' and 'X' outlines (at `coords`), `head`
/// and the known descriptor stemH. Other formats return None, so they aren't hinted, and so do
/// faces whose `post` table doesn't name the glyphs 'o' and 'X': CoreGraphics finds them by name,
/// not through `cmap`, and draws a face without them (a subset with `post` format 3, PingFang)
/// unhinted.
struct MaxYPen(f64);

impl OutlinePen for MaxYPen {
    fn move_to(&mut self, _x: f32, y: f32) { self.0 = self.0.max(y as f64); }
    fn line_to(&mut self, _x: f32, y: f32) { self.0 = self.0.max(y as f64); }
    fn quad_to(&mut self, _cx0: f32, cy0: f32, _x: f32, y: f32) { self.0 = self.0.max(cy0 as f64).max(y as f64); }
    fn curve_to(&mut self, _c0x: f32, c0y: f32, _c1x: f32, c1y: f32, _x: f32, y: f32) {
        self.0 = self.0.max(c0y as f64).max(c1y as f64).max(y as f64);
    }
    fn close(&mut self) {}
}

pub(crate) fn truetype_metrics(font: &FontRef<'_>, coords: &[i16]) -> Option<HintMetrics> {
    font.table_data(Tag::new(b"glyf"))?;
    let head = font.head().ok()?;
    let upem = head.units_per_em() as f64;
    let max_y = head.y_max() as f64;
    let mut stack_loc = [NormalizedCoord::default(); 16];
    let heap_loc: Vec<NormalizedCoord>;
    let location: &[NormalizedCoord] = if coords.len() <= stack_loc.len() {
        for (dst, &src) in stack_loc.iter_mut().zip(coords) {
            *dst = NormalizedCoord::from_bits(src);
        }
        &stack_loc[..coords.len()]
    } else {
        heap_loc = coords.iter().map(|&c| NormalizedCoord::from_bits(c)).collect();
        &heap_loc
    };
    let outlines = font.outline_glyphs();
    let top = |name: (u16, &[u8])| {
        let id = post_glyph(font, name)?;
        let g = outlines.get(GlyphId::new(id as u32))?;
        let mut pen = MaxYPen(f64::NEG_INFINITY);
        g.draw(DrawSettings::unhinted(Size::new(upem as f32), LocationRef::new(location)), &mut pen).ok()?;
        Some(pen.0)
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
    let post = font.table_data(Tag::new(b"post"))?;
    let post = post.as_bytes();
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

/// The stemH CoreGraphics' font descriptor reports, which moves the hinter's lowest band. It
/// isn't in any SFNT table (`post`, `OS/2` or `cvt `), so these are the values
/// macOS 15.3 reports for the faces measured; other TrueType faces, Inter among them, report 0.
fn descriptor_stem_height(font: &FontRef<'_>) -> f64 {
    let Some(ps) = font.localized_strings(StringId::POSTSCRIPT_NAME).next() else {
        return 0.0;
    };
    // SF Pro (SFNS.ttf) at every weight and optical size tried, and Helvetica Regular. iOS's
    // file names the same design `.SFUI-...`; its stemH is unmeasured, so it reports 0 here.
    if ps.chars().take(5).eq(".SFNS".chars()) {
        79.0
    } else if ps.chars().eq("Helvetica".chars()) {
        85.0
    } else {
        0.0
    }
}
