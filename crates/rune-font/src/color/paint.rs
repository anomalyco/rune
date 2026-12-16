use crate::be::{
    F2Dot14, GlyphId, f2dot14_at, fixed_at, i16_at, slice_at, tags, tail_at, u8_at, u16_at,
    u24_at, u32_at,
};
use crate::error::FontError;
use crate::hvar::{DeltaSetIndexMap, ItemVariationStore};

const F2DOT14_SCALE: f32 = 1.0 / 16_384.0;
const FIXED_SCALE: f32 = 1.0 / 65_536.0;
const NO_VARIATION_INDEX: u32 = 0xFFFF_FFFF;

/// Gradient extend mode in `COLR` v1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Extend {
    Pad = 0,
    Repeat = 1,
    Reflect = 2,
}

/// Porter-Duff / blend compositing mode in `COLR` v1 `PaintComposite`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum CompositeMode {
    Clear = 0, Src = 1, Dest = 2, SrcOver = 3, DestOver = 4, SrcIn = 5, DestIn = 6,
    SrcOut = 7, DestOut = 8, SrcAtop = 9, DestAtop = 10, Xor = 11, Plus = 12,
    Screen = 13, Overlay = 14, Darken = 15, Lighten = 16, ColorDodge = 17, ColorBurn = 18,
    HardLight = 19, SoftLight = 20, Difference = 21, Exclusion = 22, Multiply = 23,
    HslHue = 24, HslSaturation = 25, HslColor = 26, HslLuminosity = 27,
}

impl CompositeMode {
    fn from_u8(v: u8) -> Option<Self> {
        Some(match v {
            0 => Self::Clear, 1 => Self::Src, 2 => Self::Dest, 3 => Self::SrcOver,
            4 => Self::DestOver, 5 => Self::SrcIn, 6 => Self::DestIn, 7 => Self::SrcOut,
            8 => Self::DestOut, 9 => Self::SrcAtop, 10 => Self::DestAtop, 11 => Self::Xor,
            12 => Self::Plus, 13 => Self::Screen, 14 => Self::Overlay, 15 => Self::Darken,
            16 => Self::Lighten, 17 => Self::ColorDodge, 18 => Self::ColorBurn,
            19 => Self::HardLight, 20 => Self::SoftLight, 21 => Self::Difference,
            22 => Self::Exclusion, 23 => Self::Multiply, 24 => Self::HslHue,
            25 => Self::HslSaturation, 26 => Self::HslColor, 27 => Self::HslLuminosity,
            _ => return None,
        })
    }
}

/// Single stop in a `COLR` v1 gradient [`ColorLine`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ColorStop {
    pub stop_offset: f32,
    pub palette_index: u16,
    pub alpha: f32,
}

/// Borrowed `COLR` v1 `ColorLine` / `VarColorLine` descriptor.
#[derive(Clone, Copy, Debug)]
pub struct ColorLine<'a> {
    pub extend: Extend,
    stops: &'a [u8],
    count: usize,
    variable: bool,
    var_index_map: Option<DeltaSetIndexMap<'a>>,
    ivs: Option<ItemVariationStore<'a>>,
}

impl<'a> ColorLine<'a> {
    /// Returns the number of gradient color stops.
    #[inline]
    pub const fn len(&self) -> usize {
        self.count
    }

    /// Returns `true` when the color line contains zero stops.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Decodes stop `index` applying variation deltas at `coords` when variable.
    pub fn get(&self, index: usize, coords: &[F2Dot14]) -> Option<ColorStop> {
        if index >= self.count {
            return None;
        }
        let stride = if self.variable { 10 } else { 6 };
        let base = index * stride;
        let mut stop_offset = f2dot14_at(self.stops, base)?.to_f32();
        let palette_index = u16_at(self.stops, base + 2)?;
        let mut alpha = f2dot14_at(self.stops, base + 4)?.to_f32();
        if self.variable {
            let vbase = u32_at(self.stops, base + 6)?;
            stop_offset += var_delta(self.var_index_map, self.ivs, vbase, 0, coords) * F2DOT14_SCALE;
            alpha += var_delta(self.var_index_map, self.ivs, vbase, 1, coords) * F2DOT14_SCALE;
        }
        Some(ColorStop { stop_offset, palette_index, alpha })
    }
}

/// Axis-aligned `COLR` v1 clip box in font units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClipBox {
    pub x_min: f32,
    pub y_min: f32,
    pub x_max: f32,
    pub y_max: f32,
}

/// 2D affine matrix (`Affine2x3`) decoded from `COLR` v1 `PaintTransform`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Affine2D {
    pub xx: f32,
    pub yx: f32,
    pub xy: f32,
    pub yy: f32,
    pub dx: f32,
    pub dy: f32,
}

impl Affine2D {
    /// Identity 2D affine transform.
    pub const IDENTITY: Self = Self {
        xx: 1.0,
        yx: 0.0,
        xy: 0.0,
        yy: 1.0,
        dx: 0.0,
        dy: 0.0,
    };

    /// Returns `self` composed after `rhs` (`rhs` is applied first).
    #[inline]
    pub fn concat(self, rhs: Self) -> Self {
        Self {
            xx: self.xx * rhs.xx + self.xy * rhs.yx,
            yx: self.yx * rhs.xx + self.yy * rhs.yx,
            xy: self.xx * rhs.xy + self.xy * rhs.yy,
            yy: self.yx * rhs.xy + self.yy * rhs.yy,
            dx: self.xx * rhs.dx + self.xy * rhs.dy + self.dx,
            dy: self.yx * rhs.dx + self.yy * rhs.dy + self.dy,
        }
    }

    /// Applies this transform to point `(x, y)`.
    #[inline]
    pub fn apply(self, x: f32, y: f32) -> (f32, f32) {
        (
            self.xx * x + self.xy * y + self.dx,
            self.yx * x + self.yy * y + self.dy,
        )
    }
}

impl Default for Affine2D {
    #[inline]
    fn default() -> Self {
        Self::IDENTITY
    }
}

/// Opaque reference to a `COLR` v1 `Paint` table node inside a [`super::Colr`] table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PaintRef(usize);

impl PaintRef {
    #[inline]
    pub(super) const fn new(offset: usize) -> Self {
        Self(offset)
    }
}

/// Decoded `COLR` v1 `Paint` node (covers formats 1 through 32, with variation deltas applied).
#[derive(Clone, Copy, Debug)]
pub enum Paint<'a> {
    ColrLayers { first_layer_index: u32, num_layers: u8 },
    Solid { palette_index: u16, alpha: f32 },
    LinearGradient { color_line: ColorLine<'a>, x0: f32, y0: f32, x1: f32, y1: f32, x2: f32, y2: f32 },
    RadialGradient { color_line: ColorLine<'a>, x0: f32, y0: f32, r0: f32, x1: f32, y1: f32, r1: f32 },
    SweepGradient { color_line: ColorLine<'a>, cx: f32, cy: f32, start_angle: f32, end_angle: f32 },
    Glyph { paint: PaintRef, glyph: GlyphId },
    ColrGlyph { glyph: GlyphId },
    Transform { paint: PaintRef, affine: Affine2D },
    Translate { paint: PaintRef, dx: f32, dy: f32 },
    Scale { paint: PaintRef, sx: f32, sy: f32, cx: f32, cy: f32 },
    Rotate { paint: PaintRef, angle: f32, cx: f32, cy: f32 },
    Skew { paint: PaintRef, x_skew: f32, y_skew: f32, cx: f32, cy: f32 },
    Composite { source: PaintRef, mode: CompositeMode, backdrop: PaintRef },
}

pub(super) fn decode_paint<'a>(
    data: &'a [u8],
    vim: Option<DeltaSetIndexMap<'a>>,
    ivs: Option<ItemVariationStore<'a>>,
    paint: PaintRef,
    coords: &[F2Dot14],
) -> Result<Paint<'a>, FontError> {
    let err = FontError::InvalidTable(tags::COLR);
    let p = tail_at(data, paint.0).ok_or(err)?;
    let fmt = u8_at(p, 0).ok_or(err)?;
    let child = |off_pos: usize| -> Result<PaintRef, FontError> {
        let rel = u24_at(p, off_pos).ok_or(err)? as usize;
        let abs = paint.0.checked_add(rel).ok_or(FontError::Overflow)?;
        (abs < data.len()).then_some(PaintRef(abs)).ok_or(err)
    };
    let vb = |pos: usize, is_var: bool| -> Result<Option<u32>, FontError> {
        if is_var { Ok(Some(u32_at(p, pos).ok_or(err)?)) } else { Ok(None) }
    };
    let dv = |base: Option<u32>, idx: u32, scale: f32| -> f32 {
        base.map_or(0.0, |b| var_delta(vim, ivs, b, idx, coords) * scale)
    };
    match fmt {
        1 => Ok(Paint::ColrLayers {
            num_layers: u8_at(p, 1).ok_or(err)?,
            first_layer_index: u32_at(p, 2).ok_or(err)?,
        }),
        2 | 3 => {
            let b = vb(5, fmt == 3)?;
            Ok(Paint::Solid {
                palette_index: u16_at(p, 1).ok_or(err)?,
                alpha: f2dot14_at(p, 3).ok_or(err)?.to_f32() + dv(b, 0, F2DOT14_SCALE),
            })
        }
        4 | 5 => {
            let is_var = fmt == 5;
            let color_line = parse_color_line(p, u24_at(p, 1).ok_or(err)? as usize, is_var, vim, ivs)?;
            let b = vb(16, is_var)?;
            Ok(Paint::LinearGradient {
                color_line,
                x0: i16_at(p, 4).ok_or(err)? as f32 + dv(b, 0, 1.0),
                y0: i16_at(p, 6).ok_or(err)? as f32 + dv(b, 1, 1.0),
                x1: i16_at(p, 8).ok_or(err)? as f32 + dv(b, 2, 1.0),
                y1: i16_at(p, 10).ok_or(err)? as f32 + dv(b, 3, 1.0),
                x2: i16_at(p, 12).ok_or(err)? as f32 + dv(b, 4, 1.0),
                y2: i16_at(p, 14).ok_or(err)? as f32 + dv(b, 5, 1.0),
            })
        }
        6 | 7 => {
            let is_var = fmt == 7;
            let color_line = parse_color_line(p, u24_at(p, 1).ok_or(err)? as usize, is_var, vim, ivs)?;
            let b = vb(16, is_var)?;
            Ok(Paint::RadialGradient {
                color_line,
                x0: i16_at(p, 4).ok_or(err)? as f32 + dv(b, 0, 1.0),
                y0: i16_at(p, 6).ok_or(err)? as f32 + dv(b, 1, 1.0),
                r0: u16_at(p, 8).ok_or(err)? as f32 + dv(b, 2, 1.0),
                x1: i16_at(p, 10).ok_or(err)? as f32 + dv(b, 3, 1.0),
                y1: i16_at(p, 12).ok_or(err)? as f32 + dv(b, 4, 1.0),
                r1: u16_at(p, 14).ok_or(err)? as f32 + dv(b, 5, 1.0),
            })
        }
        8 | 9 => {
            let is_var = fmt == 9;
            let color_line = parse_color_line(p, u24_at(p, 1).ok_or(err)? as usize, is_var, vim, ivs)?;
            let b = vb(12, is_var)?;
            Ok(Paint::SweepGradient {
                color_line,
                cx: i16_at(p, 4).ok_or(err)? as f32 + dv(b, 0, 1.0),
                cy: i16_at(p, 6).ok_or(err)? as f32 + dv(b, 1, 1.0),
                start_angle: f2dot14_at(p, 8).ok_or(err)?.to_f32() + dv(b, 2, F2DOT14_SCALE),
                end_angle: f2dot14_at(p, 10).ok_or(err)?.to_f32() + dv(b, 3, F2DOT14_SCALE),
            })
        }
        10 => Ok(Paint::Glyph { paint: child(1)?, glyph: GlyphId(u16_at(p, 4).ok_or(err)?) }),
        11 => Ok(Paint::ColrGlyph { glyph: GlyphId(u16_at(p, 1).ok_or(err)?) }),
        12 | 13 => {
            let t = tail_at(p, u24_at(p, 4).ok_or(err)? as usize).ok_or(err)?;
            let b = if fmt == 13 { Some(u32_at(t, 24).ok_or(err)?) } else { None };
            Ok(Paint::Transform {
                paint: child(1)?,
                affine: Affine2D {
                    xx: fixed_at(t, 0).ok_or(err)?.to_f32() + dv(b, 0, FIXED_SCALE),
                    yx: fixed_at(t, 4).ok_or(err)?.to_f32() + dv(b, 1, FIXED_SCALE),
                    xy: fixed_at(t, 8).ok_or(err)?.to_f32() + dv(b, 2, FIXED_SCALE),
                    yy: fixed_at(t, 12).ok_or(err)?.to_f32() + dv(b, 3, FIXED_SCALE),
                    dx: fixed_at(t, 16).ok_or(err)?.to_f32() + dv(b, 4, FIXED_SCALE),
                    dy: fixed_at(t, 20).ok_or(err)?.to_f32() + dv(b, 5, FIXED_SCALE),
                },
            })
        }
        14 | 15 => {
            let b = vb(8, fmt == 15)?;
            Ok(Paint::Translate {
                paint: child(1)?,
                dx: i16_at(p, 4).ok_or(err)? as f32 + dv(b, 0, 1.0),
                dy: i16_at(p, 6).ok_or(err)? as f32 + dv(b, 1, 1.0),
            })
        }
        16..=23 => {
            let is_var = fmt % 2 == 1;
            let uniform = fmt >= 20;
            let centered = fmt == 18 || fmt == 19 || fmt == 22 || fmt == 23;
            let (sx, sy, cx, cy) = match (uniform, centered) {
                (false, false) => {
                    let b = vb(8, is_var)?;
                    (f2dot14_at(p, 4).ok_or(err)?.to_f32() + dv(b, 0, F2DOT14_SCALE),
                     f2dot14_at(p, 6).ok_or(err)?.to_f32() + dv(b, 1, F2DOT14_SCALE), 0.0, 0.0)
                }
                (false, true) => {
                    let b = vb(12, is_var)?;
                    (f2dot14_at(p, 4).ok_or(err)?.to_f32() + dv(b, 0, F2DOT14_SCALE),
                     f2dot14_at(p, 6).ok_or(err)?.to_f32() + dv(b, 1, F2DOT14_SCALE),
                     i16_at(p, 8).ok_or(err)? as f32 + dv(b, 2, 1.0),
                     i16_at(p, 10).ok_or(err)? as f32 + dv(b, 3, 1.0))
                }
                (true, false) => {
                    let b = vb(6, is_var)?;
                    let s = f2dot14_at(p, 4).ok_or(err)?.to_f32() + dv(b, 0, F2DOT14_SCALE);
                    (s, s, 0.0, 0.0)
                }
                (true, true) => {
                    let b = vb(10, is_var)?;
                    let s = f2dot14_at(p, 4).ok_or(err)?.to_f32() + dv(b, 0, F2DOT14_SCALE);
                    (s, s, i16_at(p, 6).ok_or(err)? as f32 + dv(b, 1, 1.0),
                     i16_at(p, 8).ok_or(err)? as f32 + dv(b, 2, 1.0))
                }
            };
            Ok(Paint::Scale { paint: child(1)?, sx, sy, cx, cy })
        }
        24..=27 => {
            let is_var = fmt % 2 == 1;
            let centered = fmt >= 26;
            let b = vb(if centered { 10 } else { 6 }, is_var)?;
            Ok(Paint::Rotate {
                paint: child(1)?,
                angle: f2dot14_at(p, 4).ok_or(err)?.to_f32() + dv(b, 0, F2DOT14_SCALE),
                cx: if centered { i16_at(p, 6).ok_or(err)? as f32 + dv(b, 1, 1.0) } else { 0.0 },
                cy: if centered { i16_at(p, 8).ok_or(err)? as f32 + dv(b, 2, 1.0) } else { 0.0 },
            })
        }
        28..=31 => {
            let is_var = fmt % 2 == 1;
            let centered = fmt >= 30;
            let b = vb(if centered { 12 } else { 8 }, is_var)?;
            Ok(Paint::Skew {
                paint: child(1)?,
                x_skew: f2dot14_at(p, 4).ok_or(err)?.to_f32() + dv(b, 0, F2DOT14_SCALE),
                y_skew: f2dot14_at(p, 6).ok_or(err)?.to_f32() + dv(b, 1, F2DOT14_SCALE),
                cx: if centered { i16_at(p, 8).ok_or(err)? as f32 + dv(b, 2, 1.0) } else { 0.0 },
                cy: if centered { i16_at(p, 10).ok_or(err)? as f32 + dv(b, 3, 1.0) } else { 0.0 },
            })
        }
        32 => Ok(Paint::Composite {
            source: child(1)?,
            mode: CompositeMode::from_u8(u8_at(p, 4).ok_or(err)?).ok_or(FontError::UnsupportedFormat)?,
            backdrop: child(5)?,
        }),
        _ => Err(FontError::UnsupportedFormat),
    }
}

fn parse_color_line<'a>(
    parent: &'a [u8],
    rel: usize,
    variable: bool,
    vim: Option<DeltaSetIndexMap<'a>>,
    ivs: Option<ItemVariationStore<'a>>,
) -> Result<ColorLine<'a>, FontError> {
    let err = FontError::InvalidTable(tags::COLR);
    let cl = tail_at(parent, rel).ok_or(err)?;
    let extend = match u8_at(cl, 0).ok_or(err)? {
        0 => Extend::Pad,
        1 => Extend::Repeat,
        2 => Extend::Reflect,
        _ => return Err(FontError::UnsupportedFormat),
    };
    let count = u16_at(cl, 1).ok_or(err)? as usize;
    let stride = if variable { 10 } else { 6 };
    let stops = slice_at(cl, 3, count.checked_mul(stride).ok_or(FontError::Overflow)?).ok_or(err)?;
    Ok(ColorLine { extend, stops, count, variable, var_index_map: vim, ivs })
}

#[inline]
pub(super) fn var_delta(
    vim: Option<DeltaSetIndexMap<'_>>,
    ivs: Option<ItemVariationStore<'_>>,
    base: u32,
    idx: u32,
    coords: &[F2Dot14],
) -> f32 {
    if base == NO_VARIATION_INDEX || coords.is_empty() {
        return 0.0;
    }
    let Some(store) = ivs else {
        return 0.0;
    };
    let Some(raw) = base.checked_add(idx) else {
        return 0.0;
    };
    let (outer, inner) = match vim {
        Some(map) => map.get(raw),
        None => ((raw >> 16) as u16, raw as u16),
    };
    store.compute_delta(outer, inner, coords)
}