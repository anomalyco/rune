//! Bounded 3D LUT (`.cube`) parser, CPU trilinear/tetrahedral evaluator, and GPU texture packer.

use std::fmt;

/// Minimum supported 3D LUT grid dimension per axis.
pub const MIN_LUT_SIZE: u32 = 2;

/// Maximum supported 3D LUT grid dimension per axis (`65^3 = 274,625` entries).
pub const MAX_LUT_SIZE: u32 = 65;

/// Maximum raw `.cube` text size accepted by [`Lut3d::parse_cube`] (32 MiB).
pub const MAX_CUBE_BYTES: usize = 32 * 1024 * 1024;

/// Maximum finite IEEE-754 binary16 (`f16`) magnitude used to clamp GPU LUT texels.
const MAX_F16_FINITE: f32 = 65_504.0;

/// 3D LUT interpolation mode used on both CPU and GPU.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LutInterpolation {
    /// Hardware-accelerated trilinear interpolation across 8 lattice corners.
    Trilinear,
    /// Exact 6-simplex tetrahedral interpolation for smoother hue/saturation transitions.
    #[default]
    Tetrahedral,
}

/// Validation and parsing errors returned when constructing a [`Lut3d`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LutError {
    /// Input text exceeded [`MAX_CUBE_BYTES`].
    InputTooLarge { bytes: usize, limit: usize },
    /// Missing `LUT_3D_SIZE` header directive.
    MissingSize,
    /// More than one `LUT_3D_SIZE` directive appeared.
    DuplicateSize,
    /// `LUT_3D_SIZE` outside `[MIN_LUT_SIZE, MAX_LUT_SIZE]`.
    InvalidSize(u32),
    /// A `LUT_1D_SIZE` table was provided where a 3D LUT is required.
    Unsupported1dLut,
    /// `DOMAIN_MIN` / `DOMAIN_MAX` contained non-finite values or `min >= max`.
    InvalidDomain,
    /// A header directive or RGB data row could not be parsed.
    MalformedLine { line: usize },
    /// An RGB data entry contained `NaN` or `±Inf`.
    NonFiniteValue { line: usize },
    /// The number of RGB triples did not equal `size^3`.
    EntryCountMismatch { expected: usize, actual: usize },
}

impl fmt::Display for LutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InputTooLarge { bytes, limit } => {
                write!(f, ".cube input too large ({bytes} bytes, max {limit})")
            }
            Self::MissingSize => write!(f, "missing LUT_3D_SIZE header"),
            Self::DuplicateSize => write!(f, "duplicate LUT_3D_SIZE header"),
            Self::InvalidSize(n) => {
                write!(f, "LUT_3D_SIZE {n} outside supported range {MIN_LUT_SIZE}..={MAX_LUT_SIZE}")
            }
            Self::Unsupported1dLut => write!(f, "1D .cube LUTs are not supported by Lut3d"),
            Self::InvalidDomain => write!(f, "invalid LUT domain (requires finite min < max)"),
            Self::MalformedLine { line } => write!(f, "malformed .cube line {line}"),
            Self::NonFiniteValue { line } => write!(f, "non-finite float on .cube line {line}"),
            Self::EntryCountMismatch { expected, actual } => {
                write!(f, "expected {expected} LUT entries, found {actual}")
            }
        }
    }
}

impl std::error::Error for LutError {}

/// Immutable, validated 3D color lookup table following the Adobe `.cube` lattice convention
/// (red axis fastest, then green, then blue: `index = r + size * (g + size * b)`).
#[derive(Clone, Debug, PartialEq)]
pub struct Lut3d {
    title: Option<String>,
    size: u32,
    domain_min: [f32; 3],
    domain_max: [f32; 3],
    data: Vec<[f32; 3]>,
    content_hash: u64,
}

impl Lut3d {
    /// Builds an exact identity `size × size × size` 3D LUT over `[0.0, 1.0]^3`.
    pub fn identity(size: u32) -> Result<Self, LutError> {
        validate_size(size)?;
        let n = size as usize;
        let denom = (size - 1) as f32;
        let mut data = Vec::with_capacity(n * n * n);
        for b in 0..size {
            let fb = b as f32 / denom;
            for g in 0..size {
                let fg = g as f32 / denom;
                for r in 0..size {
                    data.push([r as f32 / denom, fg, fb]);
                }
            }
        }
        Self::from_rgb_data(size, [0.0; 3], [1.0; 3], data)
    }

    /// Constructs a validated 3D LUT from raw RGB lattice samples (red fastest, then green, blue).
    pub fn from_rgb_data(
        size: u32,
        domain_min: [f32; 3],
        domain_max: [f32; 3],
        data: Vec<[f32; 3]>,
    ) -> Result<Self, LutError> {
        validate_size(size)?;
        validate_domain(domain_min, domain_max)?;
        let expected = expected_entries(size);
        if data.len() != expected {
            return Err(LutError::EntryCountMismatch { expected, actual: data.len() });
        }
        for (i, rgb) in data.iter().enumerate() {
            if !rgb[0].is_finite() || !rgb[1].is_finite() || !rgb[2].is_finite() {
                return Err(LutError::NonFiniteValue { line: i + 1 });
            }
        }
        let content_hash = hash_lut(size, domain_min, domain_max, &data);
        Ok(Self { title: None, size, domain_min, domain_max, data, content_hash })
    }

    /// Parses an Adobe `.cube` 3D LUT with bounded dimensions and strict finite-float checks.
    pub fn parse_cube(text: &str) -> Result<Self, LutError> {
        if text.len() > MAX_CUBE_BYTES {
            return Err(LutError::InputTooLarge { bytes: text.len(), limit: MAX_CUBE_BYTES });
        }
        let max_entries = expected_entries(MAX_LUT_SIZE);
        let mut title: Option<String> = None;
        let mut size: Option<u32> = None;
        let mut domain_min = [0.0f32; 3];
        let mut domain_max = [1.0f32; 3];
        let mut data: Vec<[f32; 3]> = Vec::new();

        for (idx, raw_line) in text.lines().enumerate() {
            let line_no = idx + 1;
            let trimmed_start = raw_line.trim_start();
            if trimmed_start.is_empty() || trimmed_start.starts_with('#') {
                continue;
            }
            if let Some(rest) = strip_keyword(trimmed_start, "TITLE") {
                let t = rest.trim();
                let cleaned = t
                    .strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'))
                    .unwrap_or(t);
                title = Some(cleaned.to_owned());
                continue;
            }
            let line = raw_line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            if strip_keyword(line, "LUT_1D_SIZE").is_some()
                || strip_keyword(line, "LUT_1D_INPUT_RANGE").is_some()
            {
                return Err(LutError::Unsupported1dLut);
            }
            if let Some(rest) = strip_keyword(line, "LUT_3D_SIZE") {
                if size.is_some() {
                    return Err(LutError::DuplicateSize);
                }
                let n = parse_single_u32(rest, line_no)?;
                validate_size(n)?;
                size = Some(n);
                let expected = expected_entries(n);
                if data.capacity() < expected {
                    data.reserve_exact(expected - data.len());
                }
                continue;
            }
            if let Some(rest) = strip_keyword(line, "DOMAIN_MIN") {
                domain_min = parse_triple_f32(rest, line_no)?;
                continue;
            }
            if let Some(rest) = strip_keyword(line, "DOMAIN_MAX") {
                domain_max = parse_triple_f32(rest, line_no)?;
                continue;
            }
            if let Some(rest) = strip_keyword(line, "LUT_3D_INPUT_RANGE") {
                let mut parts = rest.split_whitespace();
                let (Some(a), Some(b), None) = (parts.next(), parts.next(), parts.next()) else {
                    return Err(LutError::MalformedLine { line: line_no });
                };
                let lo: f32 = a.parse().map_err(|_| LutError::MalformedLine { line: line_no })?;
                let hi: f32 = b.parse().map_err(|_| LutError::MalformedLine { line: line_no })?;
                if !lo.is_finite() || !hi.is_finite() || lo >= hi {
                    return Err(LutError::InvalidDomain);
                }
                domain_min = [lo; 3];
                domain_max = [hi; 3];
                continue;
            }

            let rgb = parse_triple_f32(line, line_no)?;
            if data.len() >= max_entries {
                let expected = size.map_or(max_entries, expected_entries);
                return Err(LutError::EntryCountMismatch { expected, actual: data.len() + 1 });
            }
            data.push(rgb);
        }

        let size = size.ok_or(LutError::MissingSize)?;
        validate_domain(domain_min, domain_max)?;
        let expected = expected_entries(size);
        if data.len() != expected {
            return Err(LutError::EntryCountMismatch { expected, actual: data.len() });
        }
        let content_hash = hash_lut(size, domain_min, domain_max, &data);
        Ok(Self { title, size, domain_min, domain_max, data, content_hash })
    }

    /// Optional `TITLE` metadata from the `.cube` file.
    #[must_use]
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// Grid dimension per axis (`size × size × size` entries).
    #[must_use]
    pub const fn size(&self) -> u32 {
        self.size
    }

    /// Minimum input domain per channel.
    #[must_use]
    pub const fn domain_min(&self) -> [f32; 3] {
        self.domain_min
    }

    /// Maximum input domain per channel.
    #[must_use]
    pub const fn domain_max(&self) -> [f32; 3] {
        self.domain_max
    }

    /// Raw RGB lattice samples in `.cube` order (`r + size * (g + size * b)`).
    #[must_use]
    pub fn data(&self) -> &[[f32; 3]] {
        &self.data
    }

    /// Deterministic 64-bit content hash for GPU 3D texture caching.
    #[must_use]
    pub const fn content_hash(&self) -> u64 {
        self.content_hash
    }

    /// Evaluates the 3D LUT at `rgb` using `mode`.
    #[must_use]
    pub fn sample(&self, rgb: [f32; 3], mode: LutInterpolation) -> [f32; 3] {
        match mode {
            LutInterpolation::Trilinear => self.sample_trilinear(rgb),
            LutInterpolation::Tetrahedral => self.sample_tetrahedral(rgb),
        }
    }

    /// Evaluates the 3D LUT using trilinear interpolation across the 8 enclosing lattice corners.
    #[must_use]
    pub fn sample_trilinear(&self, rgb: [f32; 3]) -> [f32; 3] {
        let cell = self.cell_coords(rgb);
        let (base, dr, dg, db) = (cell.base, cell.dr, cell.dg, cell.db);
        let data = &self.data[..=base + dr + dg + db];
        let c000 = data[base];
        let c100 = data[base + dr];
        let c010 = data[base + dg];
        let c110 = data[base + dr + dg];
        let c001 = data[base + db];
        let c101 = data[base + dr + db];
        let c011 = data[base + dg + db];
        let c111 = data[base + dr + dg + db];

        let c00 = lerp3(c000, c100, cell.frac[0]);
        let c10 = lerp3(c010, c110, cell.frac[0]);
        let c01 = lerp3(c001, c101, cell.frac[0]);
        let c11 = lerp3(c011, c111, cell.frac[0]);
        let c0 = lerp3(c00, c10, cell.frac[1]);
        let c1 = lerp3(c01, c11, cell.frac[1]);
        lerp3(c0, c1, cell.frac[2])
    }

    /// Evaluates the 3D LUT using exact 6-simplex tetrahedral interpolation.
    #[must_use]
    pub fn sample_tetrahedral(&self, rgb: [f32; 3]) -> [f32; 3] {
        let cell = self.cell_coords(rgb);
        let (base, dr, dg, db) = (cell.base, cell.dr, cell.dg, cell.db);
        let data = &self.data[..=base + dr + dg + db];
        let c000 = data[base];
        let c111 = data[base + dr + dg + db];
        let [fr, fg, fb] = cell.frac;

        if fr >= fg {
            if fg >= fb {
                tetra_combine(c000, data[base + dr], data[base + dr + dg], c111, fr, fg, fb)
            } else if fr >= fb {
                tetra_combine(c000, data[base + dr], data[base + dr + db], c111, fr, fb, fg)
            } else {
                tetra_combine(c000, data[base + db], data[base + dr + db], c111, fb, fr, fg)
            }
        } else if fb > fg {
            tetra_combine(c000, data[base + db], data[base + dg + db], c111, fb, fg, fr)
        } else if fb > fr {
            tetra_combine(c000, data[base + dg], data[base + dg + db], c111, fg, fb, fr)
        } else {
            tetra_combine(c000, data[base + dg], data[base + dr + dg], c111, fg, fr, fb)
        }
    }

    /// Packs the 3D LUT as tight `Rgba16Float` bytes (`size * size * size * 8` bytes, alpha `1.0`)
    /// ready for `Queue::write_texture` onto a `TextureDimension::D3` `Rgba16Float` texture.
    /// Finite values outside IEEE-754 binary16 range are clamped to `±65504.0` so GPU sampling
    /// never turns finite LUT entries into `±Inf`.
    #[must_use]
    pub fn pack_rgba16f(&self) -> Vec<u8> {
        let one = f32_to_f16(1.0).to_le_bytes();
        let mut bytes = Vec::with_capacity(self.data.len() * 8);
        for &[r, g, b] in &self.data {
            for ch in [r, g, b] {
                let clamped = ch.clamp(-MAX_F16_FINITE, MAX_F16_FINITE);
                bytes.extend_from_slice(&f32_to_f16(clamped).to_le_bytes());
            }
            bytes.extend_from_slice(&one);
        }
        bytes
    }

    /// Packs the 3D LUT as tight `Rgba8Unorm` bytes (`size * size * size * 4` bytes, alpha `255`)
    /// for 8-bit fallback devices that lack half-float texture support.
    #[must_use]
    pub fn pack_rgba8_unorm(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(self.data.len() * 4);
        for &[r, g, b] in &self.data {
            bytes.push((r.clamp(0.0, 1.0) * 255.0).round() as u8);
            bytes.push((g.clamp(0.0, 1.0) * 255.0).round() as u8);
            bytes.push((b.clamp(0.0, 1.0) * 255.0).round() as u8);
            bytes.push(255);
        }
        bytes
    }

    #[inline]
    fn cell_coords(&self, rgb: [f32; 3]) -> CellCoords {
        // Constructors enforce `MIN_LUT_SIZE <= size <= MAX_LUT_SIZE` (`2..=65`) and
        // `data.len() == size^3` (`<= 274,625`), so `base + dr + dg + db <= data.len() - 1`
        // without overflowing `usize` on 32-bit or 64-bit targets.
        let n = self.size as usize;
        let max_idx = n - 1;
        let max_f = max_idx as f64;
        let mut lo = [0usize; 3];
        let mut frac = [0.0f32; 3];
        for c in 0..3 {
            // Skip subtracting `+0.0` and dividing by `1.0` for standard `[0.0, 1.0]` channels;
            // checking `to_bits() == 0` keeps a `-0.0` minimum on the exact `(-0.0 - -0.0) == +0.0`
            // path.
            let raw = if self.domain_min[c].to_bits() == 0 && self.domain_max[c] == 1.0 {
                f64::from(rgb[c])
            } else {
                let min = f64::from(self.domain_min[c]);
                let denom = f64::from(self.domain_max[c]) - min;
                if denom == 0.0 {
                    0.0
                } else {
                    (f64::from(rgb[c]) - min) / denom
                }
            };
            let norm = if raw.is_finite() {
                raw.clamp(0.0, 1.0)
            } else if raw > 0.0 {
                1.0
            } else {
                0.0
            };
            let scaled = norm * max_f;
            let idx = (scaled.floor() as usize).min(max_idx);
            lo[c] = idx;
            frac[c] = (scaled - idx as f64).clamp(0.0, 1.0) as f32;
        }
        let base = lo[0] + n * (lo[1] + n * lo[2]);
        let dr = usize::from(lo[0] < max_idx);
        let dg = if lo[1] < max_idx { n } else { 0 };
        let db = if lo[2] < max_idx { n * n } else { 0 };
        CellCoords { base, dr, dg, db, frac }
    }
}

struct CellCoords {
    base: usize,
    dr: usize,
    dg: usize,
    db: usize,
    frac: [f32; 3],
}

#[inline]
fn finite_f32(v: f64) -> f32 {
    if v.is_nan() { 0.0 } else { (v as f32).clamp(-f32::MAX, f32::MAX) }
}

#[inline]
fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let t = f64::from(t);
    std::array::from_fn(|i| {
        let a_i = f64::from(a[i]);
        let b_i = f64::from(b[i]);
        finite_f32(a_i + (b_i - a_i) * t)
    })
}

#[inline]
fn tetra_combine(
    c0: [f32; 3],
    c1: [f32; 3],
    c2: [f32; 3],
    c3: [f32; 3],
    w1: f32,
    w2: f32,
    w3: f32,
) -> [f32; 3] {
    let (w1, w2, w3) = (f64::from(w1), f64::from(w2), f64::from(w3));
    std::array::from_fn(|i| {
        let v0 = f64::from(c0[i]);
        let v1 = f64::from(c1[i]);
        let v2 = f64::from(c2[i]);
        let v3 = f64::from(c3[i]);
        finite_f32(v0 + w1 * (v1 - v0) + w2 * (v2 - v1) + w3 * (v3 - v2))
    })
}

fn validate_size(size: u32) -> Result<(), LutError> {
    if !(MIN_LUT_SIZE..=MAX_LUT_SIZE).contains(&size) {
        return Err(LutError::InvalidSize(size));
    }
    Ok(())
}

fn validate_domain(min: [f32; 3], max: [f32; 3]) -> Result<(), LutError> {
    for c in 0..3 {
        if !min[c].is_finite() || !max[c].is_finite() || min[c] >= max[c] {
            return Err(LutError::InvalidDomain);
        }
    }
    Ok(())
}

fn expected_entries(size: u32) -> usize {
    let n = size as usize;
    n * n * n
}

fn strip_keyword<'a>(line: &'a str, keyword: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(keyword)?;
    if rest.is_empty() {
        return Some(rest);
    }
    let first = rest.as_bytes()[0];
    if first.is_ascii_whitespace() { Some(rest.trim()) } else { None }
}

fn parse_single_u32(rest: &str, line: usize) -> Result<u32, LutError> {
    let mut parts = rest.split_whitespace();
    let (Some(tok), None) = (parts.next(), parts.next()) else {
        return Err(LutError::MalformedLine { line });
    };
    tok.parse::<u32>().map_err(|_| LutError::MalformedLine { line })
}

fn parse_triple_f32(rest: &str, line: usize) -> Result<[f32; 3], LutError> {
    let mut parts = rest.split_whitespace();
    let (Some(a), Some(b), Some(c), None) = (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(LutError::MalformedLine { line });
    };
    let r: f32 = a.parse().map_err(|_| LutError::MalformedLine { line })?;
    let g: f32 = b.parse().map_err(|_| LutError::MalformedLine { line })?;
    let b_val: f32 = c.parse().map_err(|_| LutError::MalformedLine { line })?;
    if !r.is_finite() || !g.is_finite() || !b_val.is_finite() {
        return Err(LutError::NonFiniteValue { line });
    }
    Ok([r, g, b_val])
}

/// Deterministic 64-bit FNV-1a hash helper shared across the grading module.
pub(crate) const fn fnv1a_update(mut hash: u64, bytes: &[u8]) -> u64 {
    let mut i = 0;
    while i < bytes.len() {
        hash ^= bytes[i] as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
        i += 1;
    }
    hash
}

pub(crate) const FNV1A_OFFSET_BASIS: u64 = 0xCBF2_9CE4_8422_2325;

fn canonical_f32_bits(v: f32) -> [u8; 4] {
    let clean = if v == 0.0 { 0.0f32 } else { v };
    clean.to_le_bytes()
}

fn hash_lut(size: u32, domain_min: [f32; 3], domain_max: [f32; 3], data: &[[f32; 3]]) -> u64 {
    let mut h = fnv1a_update(FNV1A_OFFSET_BASIS, &size.to_le_bytes());
    for v in domain_min {
        h = fnv1a_update(h, &canonical_f32_bits(v));
    }
    for v in domain_max {
        h = fnv1a_update(h, &canonical_f32_bits(v));
    }
    for rgb in data {
        for v in *rgb {
            h = fnv1a_update(h, &canonical_f32_bits(v));
        }
    }
    h
}

/// Encodes an IEEE-754 `f32` into IEEE-754 binary16 (`f16`) bits with round-to-nearest-even.
#[must_use]
pub(crate) fn f32_to_f16(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32;
    let mant = bits & 0x007F_FFFF;

    if exp == 255 {
        return if mant == 0 {
            sign | 0x7C00
        } else {
            sign | 0x7E00 | ((mant >> 13) as u16)
        };
    }

    let unbiased = exp - 127;
    if unbiased > 15 {
        return sign | 0x7C00;
    }
    if unbiased >= -14 {
        let mut h_exp = (unbiased + 15) as u32;
        let mut rounded = mant + 0x0FFF + ((mant >> 13) & 1);
        if rounded >= 0x0080_0000 {
            rounded = 0;
            h_exp += 1;
            if h_exp >= 31 {
                return sign | 0x7C00;
            }
        }
        return sign | (((h_exp << 10) | (rounded >> 13)) as u16);
    }
    if unbiased >= -24 {
        let shift = (-14 - unbiased) as u32;
        let sig = mant | 0x0080_0000;
        let half_lsb = 1u32 << (shift + 12);
        let sticky = sig & (half_lsb - 1);
        let lsb = (sig >> (shift + 13)) & 1;
        let round_up = u32::from((sig & half_lsb) != 0 && (sticky != 0 || lsb != 0));
        let h_mant = (sig >> (shift + 13)) + round_up;
        return sign | (h_mant as u16);
    }
    sign
}

/// Decodes IEEE-754 binary16 (`f16`) bits into an `f32`.
#[must_use]
#[cfg(test)]
pub(crate) fn f16_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits & 0x8000) << 16;
    let exp = u32::from((bits >> 10) & 0x1F);
    let mant = u32::from(bits & 0x03FF);
    if exp == 0 {
        if mant == 0 {
            return f32::from_bits(sign);
        }
        let val = (mant as f32) * (1.0 / 16_777_216.0);
        return if sign != 0 { -val } else { val };
    }
    if exp == 31 {
        let inf_nan = sign | 0x7F80_0000 | (mant << 13) | if mant != 0 { 0x0040_0000 } else { 0 };
        return f32::from_bits(inf_nan);
    }
    f32::from_bits(sign | ((exp + 112) << 23) | (mant << 13))
}
