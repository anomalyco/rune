use alloc::vec::Vec;

use rune_alloc::SmallVec;

use crate::be::{Cursor, F2Dot14, Tag, tags};
use crate::error::FontError;
use crate::hvar::ItemVariationStore;

const MAX_DICT_STACK: usize = 513;

/// Parsed fields of a CFF/CFF2 Top DICT or FDArray Font DICT.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct TopDict {
    pub charset_offset: Option<usize>,
    pub charstrings_offset: Option<usize>,
    pub private: Option<(usize, usize)>,
    pub fd_array_offset: Option<usize>,
    pub fd_select_offset: Option<usize>,
    pub vstore_offset: Option<usize>,
    pub font_matrix: Option<[f32; 6]>,
    pub is_cid: bool,
}

/// Parsed fields of a CFF/CFF2 Private DICT.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct PrivateDict {
    pub subrs_offset: Option<usize>,
    pub vsindex: u16,
}

#[derive(Clone, Copy, Debug)]
enum Operand {
    Int(i32),
    Real(f64),
}

impl Default for Operand {
    #[inline]
    fn default() -> Self {
        Self::Int(0)
    }
}

impl Operand {
    #[inline]
    fn as_f32(self) -> f32 {
        match self {
            Self::Int(v) => v as f32,
            Self::Real(v) => v as f32,
        }
    }

    #[inline]
    fn as_f64(self) -> f64 {
        match self {
            Self::Int(v) => v as f64,
            Self::Real(v) => v,
        }
    }

    #[inline]
    fn as_usize(self) -> Option<usize> {
        match self {
            Self::Int(v) if v >= 0 => Some(v as usize),
            _ => None,
        }
    }

    #[inline]
    fn as_u16(self) -> Option<u16> {
        match self {
            Self::Int(v) => u16::try_from(v).ok(),
            _ => None,
        }
    }
}

/// Parses a CFF v1 or CFF2 Top DICT (or Font DICT inside `FDArray`).
pub(crate) fn parse_top_dict(data: &[u8], is_cff2: bool) -> Result<TopDict, FontError> {
    let tag = if is_cff2 { tags::CFF2 } else { tags::CFF };
    let err = FontError::InvalidTable(tag);
    let mut cur = Cursor::new(data);
    let mut stack = [Operand::Int(0); 48];
    let mut sp = 0usize;
    let mut out = TopDict::default();

    while cur.remaining() > 0 {
        let b0 = cur.read_u8()?;
        if is_dict_operator(b0) {
            let op = if b0 == 12 {
                0x0C00 | cur.read_u8().map_err(|_| err)? as u16
            } else {
                b0 as u16
            };
            match op {
                15 if !is_cff2 && sp >= 1 => out.charset_offset = stack[0].as_usize(),
                17 if sp >= 1 => out.charstrings_offset = stack[0].as_usize(),
                18 if sp >= 2 => {
                    if let (Some(sz), Some(off)) = (stack[0].as_usize(), stack[1].as_usize()) {
                        out.private = Some((sz, off));
                    }
                }
                24 if is_cff2 && sp >= 1 => out.vstore_offset = stack[0].as_usize(),
                0x0C07 if sp >= 6 => {
                    let m = [
                        stack[0].as_f32(),
                        stack[1].as_f32(),
                        stack[2].as_f32(),
                        stack[3].as_f32(),
                        stack[4].as_f32(),
                        stack[5].as_f32(),
                    ];
                    if !m.iter().all(|v| v.is_finite()) {
                        return Err(err);
                    }
                    out.font_matrix = Some(m);
                }
                0x0C1E => out.is_cid = true,
                0x0C24 if sp >= 1 => out.fd_array_offset = stack[0].as_usize(),
                0x0C25 if sp >= 1 => out.fd_select_offset = stack[0].as_usize(),
                _ => {}
            }
            sp = 0;
        } else {
            let val = read_dict_operand(b0, &mut cur, tag)?;
            if sp < stack.len() {
                stack[sp] = val;
                sp += 1;
            }
        }
    }
    Ok(out)
}

/// Parses a CFF v1 or CFF2 Private DICT, honoring CFF2 `vsindex` and `blend` operators.
pub(crate) fn parse_private_dict(
    data: &[u8],
    is_cff2: bool,
    vstore: Option<ItemVariationStore<'_>>,
    coords: &[F2Dot14],
    scalars: &mut Vec<f32>,
) -> Result<PrivateDict, FontError> {
    let tag = if is_cff2 { tags::CFF2 } else { tags::CFF };
    let err = FontError::InvalidTable(tag);
    let mut cur = Cursor::new(data);
    let mut stack: SmallVec<Operand, 48> = SmallVec::new();
    let mut out = PrivateDict::default();
    let mut region_count = 0usize;
    let mut scalars_loaded = false;

    while cur.remaining() > 0 {
        let b0 = cur.read_u8()?;
        if is_dict_operator(b0) {
            let op = if b0 == 12 {
                0x0C00 | cur.read_u8().map_err(|_| err)? as u16
            } else {
                b0 as u16
            };
            match op {
                19 if !stack.is_empty() => {
                    out.subrs_offset = stack[0].as_usize();
                    stack.clear();
                }
                22 if is_cff2 && !stack.is_empty() => {
                    out.vsindex = stack[0].as_u16().ok_or(err)?;
                    scalars_loaded = false;
                    stack.clear();
                }
                23 if is_cff2 => {
                    if !scalars_loaded {
                        region_count = load_scalars(vstore, out.vsindex, coords, scalars)?;
                        scalars_loaded = true;
                    }
                    let n = stack.pop().and_then(Operand::as_usize).ok_or(err)?;
                    let total = n
                        .checked_mul(region_count.checked_add(1).ok_or(FontError::Overflow)?)
                        .ok_or(FontError::Overflow)?;
                    if stack.len() < total {
                        return Err(err);
                    }
                    let base = stack.len() - total;
                    let deltas = base + n;
                    for i in 0..n {
                        let mut acc = stack[base + i].as_f64();
                        for j in 0..region_count {
                            let s = scalars.get(j).copied().unwrap_or(0.0) as f64;
                            acc += stack[deltas + i * region_count + j].as_f64() * s;
                        }
                        if !acc.is_finite() {
                            return Err(err);
                        }
                        stack[base + i] = Operand::Real(acc);
                    }
                    stack.truncate(base + n);
                }
                _ => stack.clear(),
            }
        } else {
            if stack.len() >= MAX_DICT_STACK {
                return Err(err);
            }
            let val = read_dict_operand(b0, &mut cur, tag)?;
            if stack.len() == stack.capacity() {
                stack.try_reserve(1).map_err(|_| FontError::OutOfMemory)?;
            }
            stack.push(val);
        }
    }
    Ok(out)
}

#[inline]
fn load_scalars(
    vstore: Option<ItemVariationStore<'_>>,
    vsindex: u16,
    coords: &[F2Dot14],
    scalars: &mut Vec<f32>,
) -> Result<usize, FontError> {
    scalars.clear();
    let Some(store) = vstore else {
        return Ok(0);
    };
    Ok(store.region_scalars(vsindex, coords, scalars)?.unwrap_or(0))
}

#[inline]
const fn is_dict_operator(b0: u8) -> bool {
    b0 <= 27
}

fn read_dict_operand(b0: u8, cur: &mut Cursor<'_>, tag: Tag) -> Result<Operand, FontError> {
    let err = FontError::InvalidTable(tag);
    match b0 {
        28 => Ok(Operand::Int(cur.read_i16().map_err(|_| err)? as i32)),
        29 => Ok(Operand::Int(cur.read_i32().map_err(|_| err)?)),
        30 => read_bcd_real(cur, err).map(Operand::Real),
        32..=246 => Ok(Operand::Int(b0 as i32 - 139)),
        247..=250 => {
            let b1 = cur.read_u8().map_err(|_| err)? as i32;
            Ok(Operand::Int((b0 as i32 - 247) * 256 + b1 + 108))
        }
        251..=254 => {
            let b1 = cur.read_u8().map_err(|_| err)? as i32;
            Ok(Operand::Int(-(b0 as i32 - 251) * 256 - b1 - 108))
        }
        _ => Err(err),
    }
}

fn read_bcd_real(cur: &mut Cursor<'_>, err: FontError) -> Result<f64, FontError> {
    let mut neg = false;
    let mut in_frac = false;
    let mut in_exp = false;
    let mut exp_neg = false;
    let mut mantissa = 0.0f64;
    let mut frac_scale = 0.1f64;
    let mut exp = 0i32;

    loop {
        let byte = cur.read_u8().map_err(|_| err)?;
        for nib in [byte >> 4, byte & 0x0F] {
            match nib {
                0..=9 => {
                    let d = nib as i32;
                    if in_exp {
                        exp = exp.saturating_mul(10).saturating_add(d).min(1000);
                    } else if in_frac {
                        mantissa += d as f64 * frac_scale;
                        frac_scale *= 0.1;
                    } else {
                        mantissa = mantissa * 10.0 + d as f64;
                    }
                }
                0xA => in_frac = true,
                0xB => {
                    in_exp = true;
                    exp_neg = false;
                }
                0xC => {
                    in_exp = true;
                    exp_neg = true;
                }
                0xE => neg = true,
                0xF => {
                    let signed_exp = if exp_neg { -exp } else { exp };
                    let val = apply_pow10(mantissa, signed_exp);
                    if !val.is_finite() {
                        return Err(err);
                    }
                    return Ok(if neg { -val } else { val });
                }
                _ => return Err(err),
            }
        }
    }
}

fn apply_pow10(mut val: f64, exp: i32) -> f64 {
    if val == 0.0 || exp == 0 {
        return val;
    }
    if exp > 308 {
        return f64::INFINITY;
    }
    if exp < -324 {
        return 0.0;
    }
    let mut e = exp.unsigned_abs();
    let mut base = if exp > 0 { 10.0f64 } else { 0.1f64 };
    while e > 0 {
        if (e & 1) != 0 {
            val *= base;
        }
        base *= base;
        e >>= 1;
    }
    val
}