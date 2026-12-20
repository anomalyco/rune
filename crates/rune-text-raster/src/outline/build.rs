//! One glyph's outline as the GPU reads it: quadratic Béziers in font units (y up), split into
//! xy-monotone pieces, CoreText's dilation pieces and bevel connectors, filed into row bands.
//!
//! The monotone split and the bands port windfoil-algorithm's `geometry.js` and `bands.js`
//! (Apache-2.0). Dilation is CoreGraphics' (see `text/macos/smoothing.rs`): every monotone piece
//! moves by the signs of its direction, sides ±r, tops +2r, bottoms not at all, and straight
//! bevels join the moved pieces. The moves are a code per piece, so one record serves every
//! radius and the shader applies `r` per pixel. A connector is a line between two moved copies of
//! one point, owned by a single band.

mod bounded;

pub use bounded::build_bounded_closed;
use rune_svg::Command;

/// A flat quadratic: x0, y0, cx, cy, x1, y1.
type Quad = [f64; 6];

/// Pieces per band the bands aim for.
const TARGET_PER_BAND: usize = 10;
const MAX_BANDS: usize = 64;
/// Bands with more elements than this sort them by right edge, so the shader stops early.
pub const SORT_MIN: usize = 4;
/// Marks a connector in an element's code word.
pub const CONNECTOR: u32 = 1 << 8;

/// A built record, positions relative to its own first texel.
#[derive(Clone, Debug)]
pub struct Built {
    pub texels: Vec<[u32; 4]>,
    /// Ink box in font units before dilation: x0, y0, x1, y1 (y up).
    pub bbox: [f32; 4],
    /// Font units per em.
    #[allow(dead_code)]
    pub upem: f32,
}

/// Band, curve and texel counts verified when building a bounded diagram outline record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiagramBuildStats {
    pub band_count: u32,
    pub total_curves: usize,
    pub max_curves_in_band: usize,
    pub texel_count: usize,
}

/// A built bounded diagram record paired with its verified [`DiagramBuildStats`].
#[derive(Clone, Debug)]
pub struct BoundedBuilt {
    pub built: Built,
    pub stats: DiagramBuildStats,
}

/// Reusable intermediate buffers for [`build_into_with_scratch`], eliminating per-glyph
/// contour, dilation, and band-CSR heap allocations during outline extraction.
pub struct BuildScratch {
    quads: Vec<Quad>,
    contour_ranges: Vec<std::ops::Range<usize>>,
    elements: Vec<Element>,
    pieces: Vec<(Quad, u32)>,
    band_counts: [u32; MAX_BANDS],
    band_offsets: [u32; MAX_BANDS + 1],
    band_items: Vec<u32>,
}

impl BuildScratch {
    pub const fn new() -> Self {
        Self {
            quads: Vec::new(),
            contour_ranges: Vec::new(),
            elements: Vec::new(),
            pieces: Vec::new(),
            band_counts: [0; MAX_BANDS],
            band_offsets: [0; MAX_BANDS + 1],
            band_items: Vec::new(),
        }
    }

    /// Total heap capacity retained across all scratch vectors (including the flat band-CSR buffer).
    pub fn heap_bytes(&self) -> usize {
        self.quads
            .capacity()
            .saturating_mul(std::mem::size_of::<Quad>())
            .saturating_add(
                self.contour_ranges
                    .capacity()
                    .saturating_mul(std::mem::size_of::<std::ops::Range<usize>>()),
            )
            .saturating_add(
                self.elements
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Element>()),
            )
            .saturating_add(
                self.pieces
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(Quad, u32)>()),
            )
            .saturating_add(
                self.band_items
                    .capacity()
                    .saturating_mul(std::mem::size_of::<u32>()),
            )
    }

    /// Clears active elements while retaining allocated capacities for subsequent glyphs.
    pub fn clear_active(&mut self) {
        self.quads.clear();
        self.contour_ranges.clear();
        self.elements.clear();
        self.pieces.clear();
        self.band_items.clear();
    }

    /// Soft-trims retained capacities down to small steady-state working floors.
    pub fn trim_soft(&mut self) {
        self.clear_active();
        if self.quads.capacity() > 256 {
            self.quads.shrink_to(128);
        }
        if self.contour_ranges.capacity() > 32 {
            self.contour_ranges.shrink_to(16);
        }
        if self.elements.capacity() > 512 {
            self.elements.shrink_to(256);
        }
        if self.pieces.capacity() > 256 {
            self.pieces.shrink_to(128);
        }
        if self.band_items.capacity() > 512 {
            self.band_items.shrink_to(256);
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn capacities_for_test(&self) -> [usize; 6] {
        [
            self.quads.capacity(),
            self.contour_ranges.capacity(),
            self.elements.capacity(),
            self.pieces.capacity(),
            // Inline CSR count/offset arrays hold no outer bucket `Vec` heap allocation.
            0,
            self.band_items.capacity(),
        ]
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn active_lens_for_test(&self) -> [usize; 5] {
        [
            self.quads.len(),
            self.contour_ranges.len(),
            self.elements.len(),
            self.pieces.len(),
            self.band_items.len(),
        ]
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn inflate_for_test(&mut self, quads: usize, buckets: usize, per_bucket: usize) {
        self.quads.reserve(quads);
        self.contour_ranges.reserve(64);
        self.elements.reserve(quads);
        self.pieces.reserve(quads);
        self.band_items.clear();
        self.band_items
            .reserve(buckets.min(MAX_BANDS).saturating_mul(per_bucket));
    }
}

/// Builds `commands` (y up, `unit` font units each) leaning `skew` (tan of the oblique angle)
/// into `out_texels`, reusing `scratch` across glyphs for zero steady-state allocations.
pub fn build_into_with_scratch(
    commands: impl Iterator<Item = Command>,
    unit: f64,
    skew: f64,
    scratch: &mut BuildScratch,
    out_texels: &mut Vec<[u32; 4]>,
) -> Option<[f32; 4]> {
    contours_into(commands, unit, skew, &mut scratch.quads, &mut scratch.contour_ranges);
    if scratch.quads.is_empty() {
        return None;
    }
    if signed_area_quads(&scratch.quads) < 0.0 {
        reverse_contours(&mut scratch.quads, &scratch.contour_ranges);
    }
    scratch.elements.clear();
    for range in &scratch.contour_ranges {
        dilation_elements_with_scratch(
            &scratch.quads[range.clone()],
            &mut scratch.pieces,
            &mut scratch.elements,
        );
    }
    let bbox = scratch.quads.iter().fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |b, q| {
        [
            b[0].min(q[0]).min(q[2]).min(q[4]),
            b[1].min(q[1]).min(q[3]).min(q[5]),
            b[2].max(q[0]).max(q[2]).max(q[4]),
            b[3].max(q[1]).max(q[3]).max(q[5]),
        ]
    });
    if !(bbox[2] >= bbox[0] && bbox[3] >= bbox[1]) {
        return None;
    }
    bands_into_with_scratch(bbox[1], bbox[3], scratch, out_texels);
    Some(bbox.map(|v| v as f32))
}

/// One drawn element: a moved monotone piece, or a connector at `q[0..2]`.
struct Element {
    q: Quad,
    code: u32,
}

impl Element {
    fn connector(&self) -> bool { self.code & CONNECTOR != 0 }
    fn y_range(&self) -> (f64, f64) { (self.q[1].min(self.q[5]), self.q[1].max(self.q[5])) }
    fn x_max(&self) -> f64 { self.q[0].max(self.q[2]).max(self.q[4]) }
}

/// Converts `commands` into flat quads in `quads` and records each contour's
/// slice span in `ranges` with identical post-`Close` trailing-segment behavior.
fn contours_into(
    commands: impl Iterator<Item = Command>,
    unit: f64,
    skew: f64,
    quads: &mut Vec<Quad>,
    ranges: &mut Vec<std::ops::Range<usize>>,
) {
    quads.clear();
    ranges.clear();
    let p = |v: rune_svg::Point| [(v.x as f64 + v.y as f64 * skew) * unit, v.y as f64 * unit];
    let (mut cur, mut start, mut open) = ([0.0; 2], [0.0; 2], false);
    let close = |quads: &mut Vec<Quad>, ranges: &mut Vec<std::ops::Range<usize>>, cur: [f64; 2], start: [f64; 2]| {
        if let Some(r) = ranges.last_mut() && r.start < r.end {
            quads.push([cur[0], cur[1], (cur[0] + start[0]) / 2.0, (cur[1] + start[1]) / 2.0, start[0], start[1]]);
            r.end = quads.len();
        }
    };
    for command in commands {
        match command {
            Command::MoveTo(a) => {
                if open { close(quads, ranges, cur, start); }
                (cur, start, open) = (p(a), p(a), true);
                let idx = quads.len();
                ranges.push(idx..idx);
            }
            Command::LineTo(a) => {
                let a = p(a);
                if let Some(r) = ranges.last_mut() {
                    quads.push([cur[0], cur[1], (cur[0] + a[0]) / 2.0, (cur[1] + a[1]) / 2.0, a[0], a[1]]);
                    r.end = quads.len();
                }
                cur = a;
            }
            Command::QuadTo(c1, a) => {
                let (c1, a) = (p(c1), p(a));
                if let Some(r) = ranges.last_mut() {
                    quads.push([cur[0], cur[1], c1[0], c1[1], a[0], a[1]]);
                    r.end = quads.len();
                }
                cur = a;
            }
            Command::CurveTo(c1, c2, a) => {
                let (c1, c2, a) = (p(c1), p(c2), p(a));
                if let Some(r) = ranges.last_mut() {
                    cubic_quads([cur, c1, c2, a], quads);
                    r.end = quads.len();
                }
                cur = a;
            }
            Command::Close => {
                if open { close(quads, ranges, cur, start); }
                (cur, open) = (start, false);
            }
        }
    }
    if open { close(quads, ranges, cur, start); }
}

/// A cubic as quadratics, as many as keep the error under `TOLERANCE` font units.
fn cubic_quads(p: [[f64; 2]; 4], out: &mut Vec<Quad>) {
    const TOLERANCE: f64 = 0.1;
    let err = cubic_quad_error(p);
    let n = ((err / TOLERANCE).cbrt().ceil() as usize).clamp(1, 16);
    cubic_quads_step(p, n, out);
}

fn cubic_quad_error(p: [[f64; 2]; 4]) -> f64 {
    // The error of one quadratic is √3/36 of the third difference.
    let d = [p[3][0] - 3.0 * p[2][0] + 3.0 * p[1][0] - p[0][0], p[3][1] - 3.0 * p[2][1] + 3.0 * p[1][1] - p[0][1]];
    (d[0] * d[0] + d[1] * d[1]).sqrt() * 3f64.sqrt() / 36.0
}

fn cubic_quads_step(p: [[f64; 2]; 4], n: usize, out: &mut Vec<Quad>) {
    let at = |t: f64| {
        let u = 1.0 - t;
        let w = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
        [0, 1].map(|k| w[0] * p[0][k] + w[1] * p[1][k] + w[2] * p[2][k] + w[3] * p[3][k])
    };
    let tangent = |t: f64| {
        let u = 1.0 - t;
        [0, 1].map(|k| 3.0 * (u * u * (p[1][k] - p[0][k]) + 2.0 * u * t * (p[2][k] - p[1][k]) + t * t * (p[3][k] - p[2][k])))
    };
    for i in 0..n {
        let (t0, t1) = (i as f64 / n as f64, (i + 1) as f64 / n as f64);
        let (a, b) = (at(t0), at(t1));
        // The control point where the end tangents of the segment meet; their midpoint estimate
        // when they're parallel.
        let (ta, tb) = (tangent(t0), tangent(t1));
        let den = ta[0] * tb[1] - ta[1] * tb[0];
        let c = if den.abs() > 1e-12 {
            let s = ((b[0] - a[0]) * tb[1] - (b[1] - a[1]) * tb[0]) / den;
            [a[0] + ta[0] * s, a[1] + ta[1] * s]
        } else {
            let m = at((t0 + t1) / 2.0);
            [2.0 * m[0] - (a[0] + b[0]) / 2.0, 2.0 * m[1] - (a[1] + b[1]) / 2.0]
        };
        // A control point far off the chord means an inflection: the midpoint fit is safer.
        let (cdx, cdy) = (b[0] - a[0], b[1] - a[1]);
        let (odx, ody) = (c[0] - (a[0] + b[0]) / 2.0, c[1] - (a[1] + b[1]) / 2.0);
        let chord2 = cdx * cdx + cdy * cdy;
        let off2 = odx * odx + ody * ody;
        let c = if den.abs() > 1e-12 && off2 <= chord2 * 4.0 { c } else {
            let m = at((t0 + t1) / 2.0);
            [2.0 * m[0] - (a[0] + b[0]) / 2.0, 2.0 * m[1] - (a[1] + b[1]) / 2.0]
        };
        out.push([a[0], a[1], c[0], c[1], b[0], b[1]]);
    }
}

/// The glyph's signed area over flattened quads: positive when outer contours run anticlockwise.
fn signed_area_quads(quads: &[Quad]) -> f64 {
    let cross = |ax: f64, ay: f64, bx: f64, by: f64| ax * by - ay * bx;
    quads.iter().map(|q| {
        2.0 * cross(q[0], q[1], q[2], q[3]) + cross(q[0], q[1], q[4], q[5]) + 2.0 * cross(q[2], q[3], q[4], q[5])
    }).sum::<f64>() / 6.0
}

/// Reverses every contour span in place so holes keep winding against the outer contours.
fn reverse_contours(quads: &mut [Quad], contour_ranges: &[std::ops::Range<usize>]) {
    for range in contour_ranges {
        let slice = &mut quads[range.clone()];
        slice.reverse();
        for q in slice {
            *q = [q[4], q[5], q[2], q[3], q[0], q[1]];
        }
    }
}

/// A contour's moved pieces and the bevels between them. The last piece is the closing line, or
/// a point where the contour already ended on its start: CoreGraphics moves that point up by r
/// alone, which shapes the bevel at the start.
fn dilation_elements_with_scratch(
    contour: &[Quad],
    pieces: &mut Vec<(Quad, u32)>,
    out: &mut Vec<Element>,
) {
    if contour.is_empty() {
        return;
    }
    pieces.clear();
    pieces.reserve(contour.len());
    for q in contour {
        let degenerate = q[0] == q[4] && q[1] == q[5];
        if degenerate {
            pieces.push((*q, code(0, 1)));
            continue;
        }
        let (split, len) = monotone_array(q);
        for &s in &split[..len] {
            pieces.push((s, direction_code(&s)));
        }
    }
    let n = pieces.len();
    out.reserve(n);
    for i in 0..n {
        let (q, c) = pieces[i];
        if q[1] != q[3] || q[1] != q[5] {
            out.push(Element { q, code: c | c << 4 });
        }
        let next = pieces[(i + 1) % n].1;
        if next != c {
            out.push(Element { q: [q[4], q[5], q[4], q[5], q[4], q[5]], code: c | next << 4 | CONNECTOR });
        }
    }
}

/// The move code of x step `x` (-1..=1) and y step `y` (0..=2), in r: `x + 1` in bits 0-1, `y`
/// in bits 2-3.
fn code(x: i32, y: i32) -> u32 {
    ((x + 1) | y << 2) as u32
}

/// CoreGraphics' move for a piece: its x by the sign of its y travel, its y up by r less r times
/// the sign of its x travel, signs taken in f32 as it takes them.
fn direction_code(q: &Quad) -> u32 {
    let sign = |v: f32| if v > 0.0 { 1 } else if v < 0.0 { -1 } else { 0 };
    let (dx, dy) = ((q[4] as f32 - q[0] as f32), (q[5] as f32 - q[1] as f32));
    code(sign(dy), 1 - sign(dx))
}

fn extremum_t(p0: f64, p1: f64, p2: f64) -> Option<f64> {
    let a = p0 - 2.0 * p1 + p2;
    if a == 0.0 {
        return None;
    }
    let t = (p0 - p1) / a;
    (t > 0.0 && t < 1.0).then_some(t)
}

fn subdivide(q: &Quad, t: f64) -> (Quad, Quad) {
    let lerp = |a: f64, b: f64| a + (b - a) * t;
    let (x01, y01, x12, y12) = (lerp(q[0], q[2]), lerp(q[1], q[3]), lerp(q[2], q[4]), lerp(q[3], q[5]));
    let (xm, ym) = (lerp(x01, x12), lerp(y01, y12));
    ([q[0], q[1], x01, y01, xm, ym], [xm, ym, x12, y12, q[4], q[5]])
}

/// `geometry.js` `pushMonotonePieces`: `q` split at its x and y extrema (at most 3 pieces).
fn monotone_array(q: &Quad) -> ([Quad; 3], usize) {
    let (tx, ty) = (extremum_t(q[0], q[2], q[4]), extremum_t(q[1], q[3], q[5]));
    let (first, second) = match (tx, ty) {
        (Some(a), Some(b)) => (Some(a.min(b)), Some(a.max(b))),
        (a, b) => (a.or(b), None),
    };
    let mut out = [[0.0; 6]; 3];
    let mut len = 0;
    let mut rest = *q;
    let mut consumed = 0.0;
    for t in [first, second].into_iter().flatten() {
        let local = (t - consumed) / (1.0 - consumed);
        if !(local > 0.0 && local < 1.0) {
            continue;
        }
        let (l, r) = subdivide(&rest, local);
        out[len] = l;
        len += 1;
        rest = r;
        consumed = t;
    }
    out[len] = rest;
    len += 1;
    (out, len)
}

/// Encodes the record's texels into `texels`: header `[band base, band count, y0, 1 / band height]`,
/// one texel per band `[first element, count]`, then each band's elements, two texels each:
/// `[p0, p1]`, `[p2, code, right edge]`. Element and band offsets are relative to the header.
fn bands_into_with_scratch(
    y0: f64,
    y1: f64,
    scratch: &mut BuildScratch,
    texels: &mut Vec<[u32; 4]>,
) {
    let elements = &scratch.elements;
    let band_counts = &mut scratch.band_counts;
    let band_offsets = &mut scratch.band_offsets;
    let band_items = &mut scratch.band_items;
    let n = elements.len();
    assert!(u32::try_from(n).is_ok(), "outline element count exceeds u32::MAX");
    let r = if n <= TARGET_PER_BAND { 1 } else { n.div_ceil(TARGET_PER_BAND).min(MAX_BANDS) };
    let inv_h = if r > 1 && y1 > y0 { r as f64 / (y1 - y0) } else { 0.0 };
    let r = if inv_h == 0.0 { 1 } else { r };
    let band = |y: f64| if inv_h == 0.0 { 0 } else { (((y - y0) * inv_h).floor().max(0.0) as usize).min(r - 1) };
    // Pass 1: count per-band references; `n <= u32::MAX` bounds each band count within `u32`.
    band_counts[..r].fill(0);
    for e in elements {
        let (lo, hi) = e.y_range();
        if e.connector() {
            band_counts[band(lo)] += 1;
            continue;
        }
        for count in &mut band_counts[band(lo)..=band(hi)] {
            *count += 1;
        }
    }
    let mut cursor = 0u32;
    band_offsets[0] = 0;
    for (slot, &count) in band_offsets[1..=r].iter_mut().zip(&band_counts[..r]) {
        cursor = cursor
            .checked_add(count)
            .expect("outline band reference count exceeds u32::MAX");
        *slot = cursor;
    }
    let total_refs = cursor as usize;
    // Pass 2: scatter element indices in ascending insertion order into the flat CSR buffer.
    let mut write = [0u32; MAX_BANDS];
    write[..r].copy_from_slice(&band_offsets[..r]);
    band_items.clear();
    band_items.resize(total_refs, 0);
    for (k, e) in elements.iter().enumerate() {
        let idx = k as u32;
        let (lo, hi) = e.y_range();
        if e.connector() {
            let b = band(lo);
            band_items[write[b] as usize] = idx;
            write[b] += 1;
            continue;
        }
        for pos in &mut write[band(lo)..=band(hi)] {
            band_items[*pos as usize] = idx;
            *pos += 1;
        }
    }
    let f = |v: f64| (v as f32).to_bits();
    let total_texels = 1usize.saturating_add(r).saturating_add(total_refs.saturating_mul(2));
    texels.clear();
    texels.reserve(total_texels);
    texels.push([1, r as u32, f(y0), (inv_h as f32).to_bits()]);
    texels.resize(1 + r, [0; 4]);
    for (b, span) in band_offsets[..=r].windows(2).enumerate() {
        let bucket = &mut band_items[span[0] as usize..span[1] as usize];
        if bucket.len() > SORT_MIN {
            rune_core::sort::small_sort_unstable_by(bucket, |&a, &c| {
                elements[c as usize]
                    .x_max()
                    .total_cmp(&elements[a as usize].x_max())
                    .then_with(|| a.cmp(&c))
                    .is_lt()
            });
        }
        texels[1 + b] = [texels.len() as u32, bucket.len() as u32, 0, 0];
        for &k in bucket.iter() {
            let e = &elements[k as usize];
            texels.push([f(e.q[0]), f(e.q[1]), f(e.q[2]), f(e.q[3])]);
            texels.push([f(e.q[4]), f(e.q[5]), e.code, f(e.x_max())]);
        }
    }
}
