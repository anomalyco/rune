use alloc::vec::Vec;

use crate::be::{F2Dot14, i16_at, tail_at, try_reserve, u16_at};
use crate::error::FontError;
use crate::hvar::ItemVariationStore;
use crate::ot::layout::{ATTACH_CURSIVE, ATTACH_MARK, ATTACH_NONE, GlyphInfo};

const VF_X_PLACEMENT: u16 = 0x0001;
const VF_Y_PLACEMENT: u16 = 0x0002;
const VF_X_ADVANCE: u16 = 0x0004;
const VF_Y_ADVANCE: u16 = 0x0008;
const VF_X_PLA_DEVICE: u16 = 0x0010;
const VF_Y_PLA_DEVICE: u16 = 0x0020;
const VF_X_ADV_DEVICE: u16 = 0x0040;
const VF_Y_ADV_DEVICE: u16 = 0x0080;
const VARIATION_INDEX_FORMAT: u16 = 0x8000;

/// Returns the encoded byte size of a `GPOS` `ValueRecord` with the given `value_format` mask.
#[inline]
pub(crate) fn value_record_size(value_format: u16) -> usize {
    (value_format & 0x00FF).count_ones() as usize * 2
}

/// Fast path extracting only the static `xAdvance` field of a `GPOS` `ValueRecord` (shared with `kern.rs`).
#[inline]
pub(crate) fn value_x_advance(data: &[u8], offset: usize, value_format: u16) -> i16 {
    if (value_format & VF_X_ADVANCE) == 0 {
        return 0;
    }
    let field_off = (value_format & 0x0003).count_ones() as usize * 2;
    i16_at(data, offset + field_off).unwrap_or(0)
}

#[derive(Clone, Copy, Default)]
pub(crate) struct ValueDelta {
    pub x_pla: f32,
    pub y_pla: f32,
    pub x_adv: f32,
    pub y_adv: f32,
}

impl ValueDelta {
    #[inline]
    pub fn apply(self, glyph: &mut GlyphInfo) {
        glyph.x_offset += self.x_pla;
        glyph.y_offset += self.y_pla;
        glyph.x_advance += self.x_adv;
        glyph.y_advance += self.y_adv;
    }
}

pub(crate) fn read_value_record(
    parent: &[u8],
    rec: &[u8],
    mut off: usize,
    fmt: u16,
    ivs: Option<ItemVariationStore<'_>>,
    coords: &[F2Dot14],
) -> ValueDelta {
    let mut out = ValueDelta::default();
    if fmt == 0 {
        return out;
    }
    if (fmt & VF_X_PLACEMENT) != 0 {
        out.x_pla = i16_at(rec, off).unwrap_or(0) as f32;
        off += 2;
    }
    if (fmt & VF_Y_PLACEMENT) != 0 {
        out.y_pla = i16_at(rec, off).unwrap_or(0) as f32;
        off += 2;
    }
    if (fmt & VF_X_ADVANCE) != 0 {
        out.x_adv = i16_at(rec, off).unwrap_or(0) as f32;
        off += 2;
    }
    if (fmt & VF_Y_ADVANCE) != 0 {
        out.y_adv = i16_at(rec, off).unwrap_or(0) as f32;
        off += 2;
    }
    if (fmt & VF_X_PLA_DEVICE) != 0 {
        out.x_pla += device_delta(parent, u16_at(rec, off).unwrap_or(0), ivs, coords);
        off += 2;
    }
    if (fmt & VF_Y_PLA_DEVICE) != 0 {
        out.y_pla += device_delta(parent, u16_at(rec, off).unwrap_or(0), ivs, coords);
        off += 2;
    }
    if (fmt & VF_X_ADV_DEVICE) != 0 {
        out.x_adv += device_delta(parent, u16_at(rec, off).unwrap_or(0), ivs, coords);
        off += 2;
    }
    if (fmt & VF_Y_ADV_DEVICE) != 0 {
        out.y_adv += device_delta(parent, u16_at(rec, off).unwrap_or(0), ivs, coords);
    }
    out
}

pub(crate) fn device_delta(
    parent: &[u8],
    offset: u16,
    ivs: Option<ItemVariationStore<'_>>,
    coords: &[F2Dot14],
) -> f32 {
    if offset == 0 || coords.is_empty() {
        return 0.0;
    }
    let Some(store) = ivs else {
        return 0.0;
    };
    let Some(dev) = tail_at(parent, offset as usize) else {
        return 0.0;
    };
    if u16_at(dev, 4) != Some(VARIATION_INDEX_FORMAT) {
        return 0.0;
    }
    let (Some(outer), Some(inner)) = (u16_at(dev, 0), u16_at(dev, 2)) else {
        return 0.0;
    };
    store.compute_delta(outer, inner, coords)
}

pub(crate) fn read_anchor(
    parent: &[u8],
    offset: u16,
    ivs: Option<ItemVariationStore<'_>>,
    coords: &[F2Dot14],
) -> Option<(f32, f32)> {
    if offset == 0 {
        return None;
    }
    let anchor = tail_at(parent, offset as usize)?;
    let format = u16_at(anchor, 0)?;
    let mut x = i16_at(anchor, 2)? as f32;
    let mut y = i16_at(anchor, 4)? as f32;
    match format {
        1 => {}
        2 => {
            u16_at(anchor, 6)?;
        }
        3 => {
            let xd = u16_at(anchor, 6)?;
            let yd = u16_at(anchor, 8)?;
            x += device_delta(anchor, xd, ivs, coords);
            y += device_delta(anchor, yd, ivs, coords);
        }
        _ => return None,
    }
    Some((x, y))
}

pub(crate) fn read_mark_record(
    mark_array: &[u8],
    cov_idx: usize,
    ivs: Option<ItemVariationStore<'_>>,
    coords: &[F2Dot14],
) -> Option<(usize, (f32, f32))> {
    let count = u16_at(mark_array, 0)? as usize;
    if cov_idx >= count {
        return None;
    }
    let base = 2 + cov_idx * 4;
    let class = u16_at(mark_array, base)? as usize;
    let anchor_off = u16_at(mark_array, base + 2)?;
    let anchor = read_anchor(mark_array, anchor_off, ivs, coords)?;
    Some((class, anchor))
}

/// Reverses an existing cursive attachment chain starting at `start` so it hangs off `new_parent`,
/// charging each traversed link against `budget`. Returns `false` after restoring all original
/// links if `budget` is exhausted or scratch reservation fails.
pub(crate) fn reverse_cursive_minor_offset(
    glyphs: &mut [GlyphInfo],
    start: usize,
    new_parent: usize,
    stack: &mut Vec<(u32, u32, i32)>,
    budget: &mut usize,
) -> bool {
    stack.clear();
    let mut cur = start;
    let mut aborted = false;
    while cur < glyphs.len() && glyphs[cur].attach_type == ATTACH_CURSIVE {
        let chain = glyphs[cur].attach_chain;
        if chain == 0 {
            break;
        }
        if *budget == 0 {
            aborted = true;
            break;
        }
        *budget -= 1;
        let Some(j) = isize::try_from(chain)
            .ok()
            .and_then(|delta| cur.checked_add_signed(delta))
        else {
            glyphs[cur].attach_chain = 0;
            break;
        };
        if chain.checked_neg().is_none() || j >= glyphs.len() || j == new_parent {
            glyphs[cur].attach_chain = 0;
            break;
        }
        if stack.try_reserve(1).is_err() {
            aborted = true;
            break;
        }
        glyphs[cur].attach_chain = 0;
        stack.push((cur as u32, j as u32, chain));
        cur = j;
    }
    if aborted {
        while let Some((c, _, chain)) = stack.pop() {
            glyphs[c as usize].attach_chain = chain;
        }
        return false;
    }
    while let Some((c, j, chain)) = stack.pop() {
        let (c, j) = (c as usize, j as usize);
        glyphs[j].y_offset = -glyphs[c].y_offset;
        glyphs[j].attach_chain = -chain;
        glyphs[j].attach_type = ATTACH_CURSIVE;
    }
    true
}

/// Resolves deferred cursive and mark attachment chains in linear time and visual glyph order,
/// reusing caller-owned scratch buffers (cycle-safe, no recursion depth limit).
pub(crate) fn resolve_attachments(
    glyphs: &mut [GlyphInfo],
    is_rtl: bool,
    adv_prefix: &mut Vec<(f64, f64)>,
    stack: &mut Vec<(u32, u32, i32)>,
) -> Result<(), FontError> {
    if !glyphs.iter().any(|g| g.attach_type != ATTACH_NONE) {
        return Ok(());
    }
    adv_prefix.clear();
    let prefix_len = glyphs.len().checked_add(1).ok_or(FontError::OutOfMemory)?;
    try_reserve(adv_prefix, prefix_len)?;
    let (mut sx, mut sy) = (0.0f64, 0.0f64);
    adv_prefix.push((0.0, 0.0));
    for g in &*glyphs {
        sx += g.x_advance as f64;
        sy += g.y_advance as f64;
        adv_prefix.push((sx, sy));
    }
    if is_rtl {
        for i in (0..glyphs.len()).rev() {
            if glyphs[i].attach_type != ATTACH_NONE {
                resolve_one(glyphs, i, adv_prefix, stack)?;
            }
        }
    } else {
        for i in 0..glyphs.len() {
            if glyphs[i].attach_type != ATTACH_NONE {
                resolve_one(glyphs, i, adv_prefix, stack)?;
            }
        }
    }
    Ok(())
}

fn resolve_one(
    glyphs: &mut [GlyphInfo],
    start: usize,
    adv_prefix: &[(f64, f64)],
    stack: &mut Vec<(u32, u32, i32)>,
) -> Result<(), FontError> {
    stack.clear();
    let mut cur = start;
    while glyphs[cur].attach_type != ATTACH_NONE {
        let kind = glyphs[cur].attach_type;
        let chain = glyphs[cur].attach_chain;
        glyphs[cur].attach_type = ATTACH_NONE;
        glyphs[cur].attach_chain = 0;
        let Ok(delta) = isize::try_from(chain) else {
            break;
        };
        let Some(parent) = cur.checked_add_signed(delta) else {
            break;
        };
        if parent >= glyphs.len() || parent == cur {
            break;
        }
        stack.try_reserve(1).map_err(|_| FontError::OutOfMemory)?;
        stack.push((cur as u32, parent as u32, kind as i32));
        cur = parent;
    }
    while let Some((cur, parent, kind)) = stack.pop() {
        let (cur, parent, kind) = (cur as usize, parent as usize, kind as u8);
        if kind == ATTACH_CURSIVE {
            glyphs[cur].y_offset += glyphs[parent].y_offset;
        } else if kind == ATTACH_MARK {
            glyphs[cur].x_offset += glyphs[parent].x_offset;
            glyphs[cur].y_offset += glyphs[parent].y_offset;
            if parent < cur {
                let ax = (adv_prefix[cur].0 - adv_prefix[parent].0) as f32;
                let ay = (adv_prefix[cur].1 - adv_prefix[parent].1) as f32;
                glyphs[cur].x_offset -= ax;
                glyphs[cur].y_offset -= ay;
            } else {
                let ax = (adv_prefix[parent].0 - adv_prefix[cur].0) as f32;
                let ay = (adv_prefix[parent].1 - adv_prefix[cur].1) as f32;
                glyphs[cur].x_offset += ax;
                glyphs[cur].y_offset += ay;
            }
        }
    }
    Ok(())
}