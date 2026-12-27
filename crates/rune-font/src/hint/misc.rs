use alloc::vec::Vec;

use crate::be::{Cursor, F2Dot14, round_f32_to_i32, tags, try_resize_fill, u16_at};
use crate::error::FontError;
use crate::gvar::{
    COUNT_MASK, EMBEDDED_PEAK_TUPLE, INTERMEDIATE_REGION, PRIVATE_POINT_NUMBERS,
    SHARED_POINT_NUMBERS, read_packed_deltas, read_packed_points, tuple_scalar,
};
use crate::hint::math::mul_16dot16;
use crate::var::has_non_zero_coords;
use crate::hint::state::Vm;
use crate::hint::zone::ProgramKind;
use crate::hint::{HintError, HintMode};

/// OpenType / FreeType v40 `GETINFO` selector and result bit constants.
pub mod getinfo_bits {
    /// Interpreter version reported by `GETINFO` (FreeType v40 / ClearType subpixel).
    pub const VERSION: i32 = 40;
    /// Selector bit 0: return interpreter version in result bits 0..=7.
    pub const SEL_VERSION: i32 = 1 << 0;
    /// Selector bit 1 / result bit 8: glyph is rotated.
    pub const SEL_ROTATED: i32 = 1 << 1;
    pub const RES_ROTATED: i32 = 1 << 8;
    /// Selector bit 2 / result bit 9: glyph is stretched.
    pub const SEL_STRETCHED: i32 = 1 << 2;
    pub const RES_STRETCHED: i32 = 1 << 9;
    /// Selector bit 3 / result bit 10: font has variations (`fvar`/`gvar` axes > 0).
    pub const SEL_VARIATIONS: i32 = 1 << 3;
    pub const RES_VARIATIONS: i32 = 1 << 10;
    /// Selector bit 6 / result bit 13: ClearType / subpixel hinting enabled.
    pub const SEL_CLEARTYPE: i32 = 1 << 6;
    pub const RES_CLEARTYPE: i32 = 1 << 13;
    /// Selector bit 10 / result bit 17: subpixel positioning enabled.
    pub const SEL_SUBPIXEL_POS: i32 = 1 << 10;
    pub const RES_SUBPIXEL_POS: i32 = 1 << 17;
    /// Selector bit 11 / result bit 18: symmetrical smoothing enabled.
    pub const SEL_SYMMETRIC: i32 = 1 << 11;
    pub const RES_SYMMETRIC: i32 = 1 << 18;
    /// Selector bit 12 / result bit 19: ClearType hinting with grayscale rendering.
    pub const SEL_GRAYSCALE_CLEARTYPE: i32 = 1 << 12;
    pub const RES_GRAYSCALE_CLEARTYPE: i32 = 1 << 19;
}

impl Vm<'_> {
    pub(crate) fn op_ws(&mut self) -> Result<(), HintError> {
        let value = self.pop()?;
        let loc = self.pop_usize()?;
        if let Some(slot) = self.storage.get_mut(loc) {
            *slot = value;
            Ok(())
        } else if self.graphics.pedantic {
            Err(HintError::InvalidStorageIndex(loc))
        } else {
            Ok(())
        }
    }

    pub(crate) fn op_rs(&mut self) -> Result<(), HintError> {
        let loc = self.pop_usize()?;
        let value = match self.storage.get(loc).copied() {
            Some(v) => v,
            None if self.graphics.pedantic => return Err(HintError::InvalidStorageIndex(loc)),
            None => 0,
        };
        self.push(value)
    }

    pub(crate) fn op_wcvtp(&mut self) -> Result<(), HintError> {
        let value = self.pop()?;
        let loc = self.pop_usize()?;
        if let Some(slot) = self.cvt.get_mut(loc) {
            *slot = value;
            Ok(())
        } else if self.graphics.pedantic {
            Err(HintError::InvalidCvtIndex(loc))
        } else {
            Ok(())
        }
    }

    pub(crate) fn op_wcvtf(&mut self) -> Result<(), HintError> {
        let value = self.pop()?;
        let loc = self.pop_usize()?;
        let scaled = mul_16dot16(value, self.graphics.retained.scale);
        if let Some(slot) = self.cvt.get_mut(loc) {
            *slot = scaled;
            Ok(())
        } else if self.graphics.pedantic {
            Err(HintError::InvalidCvtIndex(loc))
        } else {
            Ok(())
        }
    }

    pub(crate) fn op_rcvt(&mut self) -> Result<(), HintError> {
        let loc = self.pop_usize()?;
        let value = match self.cvt.get(loc).copied() {
            Some(v) => v,
            None if self.graphics.pedantic => return Err(HintError::InvalidCvtIndex(loc)),
            None => 0,
        };
        self.push(value)
    }

    pub(crate) fn op_scanctrl(&mut self) -> Result<(), HintError> {
        let n = self.pop()?;
        let threshold = n & 0xFF;
        let r = &mut self.graphics.retained;
        match threshold {
            0xFF => r.scan_control = true,
            0 => r.scan_control = false,
            _ => {
                if (n & 0x0100) != 0 && r.ppem <= threshold {
                    r.scan_control = true;
                }
                if (n & 0x0200) != 0 && r.is_rotated {
                    r.scan_control = true;
                }
                if (n & 0x0400) != 0 && r.is_stretched {
                    r.scan_control = true;
                }
                if (n & 0x0800) != 0 && r.ppem > threshold {
                    r.scan_control = false;
                }
                if (n & 0x1000) != 0 && r.is_rotated {
                    r.scan_control = false;
                }
                if (n & 0x2000) != 0 && r.is_stretched {
                    r.scan_control = false;
                }
            }
        }
        Ok(())
    }

    pub(crate) fn op_scantype(&mut self) -> Result<(), HintError> {
        let n = self.pop()?;
        self.graphics.retained.scan_type = n & 0xFFFF;
        Ok(())
    }

    pub(crate) fn op_instctrl(&mut self) -> Result<(), HintError> {
        let selector = self.pop()? as u32;
        let value = self.pop()? as u32;
        if !(1..=3).contains(&selector) {
            return Ok(());
        }
        let flag = 1u32 << (selector - 1);
        if value != 0 && value != flag {
            return Ok(());
        }
        if selector == 3 && self.graphics.retained.mode.preserves_linear_metrics() {
            return Ok(());
        }
        match (self.initial_program, selector) {
            (ProgramKind::Prep, _) => {
                self.graphics.retained.instruct_control &= !(flag as u8);
                self.graphics.retained.instruct_control |= value as u8;
            }
            (ProgramKind::Glyph, 3) => {
                self.graphics.backward_compatibility = value != 4;
            }
            _ => {}
        }
        Ok(())
    }

    pub(crate) fn op_getinfo(&mut self) -> Result<(), HintError> {
        use getinfo_bits::*;
        let selector = self.pop()?;
        let r = self.graphics.retained;
        let mut result = 0i32;
        if (selector & SEL_VERSION) != 0 {
            result = VERSION;
        }
        if (selector & SEL_ROTATED) != 0 && r.is_rotated {
            result |= RES_ROTATED;
        }
        if (selector & SEL_STRETCHED) != 0 && r.is_stretched {
            result |= RES_STRETCHED;
        }
        if (selector & SEL_VARIATIONS) != 0 && self.axis_count != 0 {
            result |= RES_VARIATIONS;
        }
        if r.mode.is_smooth() {
            if (selector & SEL_CLEARTYPE) != 0 {
                result |= RES_CLEARTYPE;
            }
            if (selector & SEL_SUBPIXEL_POS) != 0 {
                result |= RES_SUBPIXEL_POS;
            }
            if (selector & SEL_SYMMETRIC) != 0 {
                result |= RES_SYMMETRIC;
            }
            if (selector & SEL_GRAYSCALE_CLEARTYPE) != 0 && r.mode == HintMode::Vertical {
                result |= RES_GRAYSCALE_CLEARTYPE;
            }
        }
        self.push(result)
    }

    pub(crate) fn op_getvariation(&mut self, programs: &[&[u8]; 3]) -> Result<(), HintError> {
        if self.axis_count == 0 {
            return self.do_call(true, 1, 0x91, programs);
        }
        let count = self.axis_count as usize;
        self.charge_items(count)?;
        for i in 0..count {
            let coord = self.coords.get(i).copied().unwrap_or(F2Dot14::ZERO);
            self.push(coord.to_raw() as i32)?;
        }
        Ok(())
    }

    pub(crate) fn op_getdata(&mut self, programs: &[&[u8]; 3]) -> Result<(), HintError> {
        if self.axis_count == 0 {
            return self.do_call(true, 1, 0x92, programs);
        }
        self.push(17)
    }
}

/// Applies OpenType `cvar` tuple variation deltas to `cvt_26` (26.6 unscaled FUnits) before scaling.
pub(crate) fn apply_cvar_deltas(
    data: &[u8],
    axis_count: u16,
    coords: &[F2Dot14],
    cvt_26: &mut [i32],
) -> Result<(), FontError> {
    let err = FontError::InvalidTable(tags::CVAR);
    let remap = |e: FontError| match e {
        FontError::InvalidTable(_) => err,
        other => other,
    };
    if data.is_empty() || cvt_26.is_empty() || axis_count == 0 || !has_non_zero_coords(coords) {
        return Ok(());
    }
    if data.len() < 8 {
        return Err(err);
    }
    if u16_at(data, 0) != Some(1) || u16_at(data, 2) != Some(0) {
        return Err(FontError::UnsupportedFormat);
    }
    let tv_count = u16_at(data, 4).ok_or(err)?;
    let data_offset = u16_at(data, 6).ok_or(err)? as usize;
    if data_offset < 8 || data_offset > data.len() {
        return Err(err);
    }
    let has_shared = (tv_count & SHARED_POINT_NUMBERS) != 0;
    let count = (tv_count & COUNT_MASK) as usize;
    if count == 0 {
        return Ok(());
    }
    let mut header = Cursor::at(data, 8)?;
    let mut serial = Cursor::at(data, data_offset)?;
    let mut shared_pts = Vec::new();
    let mut priv_pts = Vec::new();
    let mut raw_deltas = Vec::new();
    let mut accum = Vec::new();
    try_resize_fill(&mut accum, cvt_26.len(), 0.0f32)?;
    let shared_all = if has_shared {
        read_packed_points(&mut serial, cvt_26.len(), &mut shared_pts).map_err(remap)?
    } else {
        true
    };
    let tuple_bytes = (axis_count as usize)
        .checked_mul(2)
        .ok_or(FontError::Overflow)?;
    for _ in 0..count {
        let var_size = header.read_u16().map_err(|_| err)? as usize;
        let tv_index = header.read_u16().map_err(|_| err)?;
        let peak = if (tv_index & EMBEDDED_PEAK_TUPLE) != 0 {
            Some(header.read_bytes(tuple_bytes).map_err(|_| err)?)
        } else {
            None
        };
        let inter = if (tv_index & INTERMEDIATE_REGION) != 0 {
            let s = header.read_bytes(tuple_bytes).map_err(|_| err)?;
            let e = header.read_bytes(tuple_bytes).map_err(|_| err)?;
            Some((s, e))
        } else {
            None
        };
        if header.offset() > data_offset {
            return Err(err);
        }
        let slice = serial.read_bytes(var_size).map_err(|_| err)?;
        let Some(peak) = peak else { continue };
        let scalar = tuple_scalar(axis_count as usize, peak, inter, coords);
        if scalar == 0.0 {
            continue;
        }
        let mut tcur = Cursor::new(slice);
        let use_priv = (tv_index & PRIVATE_POINT_NUMBERS) != 0;
        let is_all = if use_priv {
            read_packed_points(&mut tcur, cvt_26.len(), &mut priv_pts).map_err(remap)?
        } else if has_shared {
            shared_all
        } else {
            true
        };
        let pts = if use_priv { &priv_pts } else { &shared_pts };
        let n = if is_all { cvt_26.len() } else { pts.len() };
        read_packed_deltas(&mut tcur, n, &mut raw_deltas).map_err(remap)?;
        if is_all {
            for i in 0..cvt_26.len() {
                accum[i] += raw_deltas[i] as f32 * scalar;
            }
        } else {
            for (k, &pt) in pts.iter().enumerate() {
                accum[pt as usize] += raw_deltas[k] as f32 * scalar;
            }
        }
    }
    for (slot, delta) in cvt_26.iter_mut().zip(accum.iter()) {
        *slot = slot.wrapping_add(round_f32_to_i32(*delta * 64.0));
    }
    Ok(())
}