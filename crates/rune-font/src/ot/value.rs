use crate::be::{F2Dot14, i16_at, tail_at, u16_at};
use crate::hvar::ItemVariationStore;
use crate::ot::gsub::MAX_NESTING_DEPTH;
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
    if format == 3 {
        if let Some(xd) = u16_at(anchor, 6) {
            x += device_delta(anchor, xd, ivs, coords);
        }
        if let Some(yd) = u16_at(anchor, 8) {
            y += device_delta(anchor, yd, ivs, coords);
        }
    } else if format != 1 && format != 2 {
        return None;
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

/// Reverses an existing cursive attachment chain starting at `i` so it hangs off `new_parent`.
pub(crate) fn reverse_cursive_minor_offset(
    glyphs: &mut [GlyphInfo],
    i: usize,
    new_parent: usize,
    depth: usize,
) {
    if depth >= MAX_NESTING_DEPTH || glyphs[i].attach_type != ATTACH_CURSIVE {
        return;
    }
    let chain = glyphs[i].attach_chain;
    if chain == 0 {
        return;
    }
    glyphs[i].attach_chain = 0;
    let Ok(delta) = isize::try_from(chain) else {
        return;
    };
    let Some(j) = i.checked_add_signed(delta) else {
        return;
    };
    if j >= glyphs.len() || j == new_parent {
        return;
    }
    reverse_cursive_minor_offset(glyphs, j, new_parent, depth + 1);
    glyphs[j].y_offset = -glyphs[i].y_offset;
    glyphs[j].attach_chain = -chain;
    glyphs[j].attach_type = ATTACH_CURSIVE;
}

/// Resolves deferred cursive and mark attachment chains in visual glyph order (cycle-safe, zero-alloc).
pub(crate) fn resolve_attachments(glyphs: &mut [GlyphInfo], is_rtl: bool) {
    if is_rtl {
        for i in (0..glyphs.len()).rev() {
            if glyphs[i].attach_type != ATTACH_NONE {
                resolve_one(glyphs, i, 0);
            }
        }
    } else {
        for i in 0..glyphs.len() {
            if glyphs[i].attach_type != ATTACH_NONE {
                resolve_one(glyphs, i, 0);
            }
        }
    }
}

fn resolve_one(glyphs: &mut [GlyphInfo], i: usize, depth: usize) {
    if depth >= MAX_NESTING_DEPTH || glyphs[i].attach_type == ATTACH_NONE {
        return;
    }
    let kind = glyphs[i].attach_type;
    let chain = glyphs[i].attach_chain;
    glyphs[i].attach_type = ATTACH_NONE;
    glyphs[i].attach_chain = 0;
    let Ok(delta) = isize::try_from(chain) else {
        return;
    };
    let Some(parent) = i.checked_add_signed(delta) else {
        return;
    };
    if parent >= glyphs.len() || parent == i {
        return;
    }
    resolve_one(glyphs, parent, depth + 1);
    if kind == ATTACH_CURSIVE {
        glyphs[i].y_offset += glyphs[parent].y_offset;
    } else if kind == ATTACH_MARK {
        glyphs[i].x_offset += glyphs[parent].x_offset;
        glyphs[i].y_offset += glyphs[parent].y_offset;
        if parent < i {
            let (mut ax, mut ay) = (0.0f32, 0.0f32);
            for g in &glyphs[parent..i] {
                ax += g.x_advance;
                ay += g.y_advance;
            }
            glyphs[i].x_offset -= ax;
            glyphs[i].y_offset -= ay;
        } else {
            let (mut ax, mut ay) = (0.0f32, 0.0f32);
            for g in &glyphs[i..parent] {
                ax += g.x_advance;
                ay += g.y_advance;
            }
            glyphs[i].x_offset += ax;
            glyphs[i].y_offset += ay;
        }
    }
}