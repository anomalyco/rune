//! Apple AAT `ankr` (anchor point) and `kerx` (extended kerning) readers supporting `kerx`
//! subtable formats 0, 1, 2, 4, and 6 when `GPOS` is absent.

use core::cmp::Ordering;

use crate::be::{F2Dot14, GlyphId, i16_at, i32_at, slice_at, tail_at, u16_at, u32_at};
use crate::error::FontError;
use crate::glyf::{GlyphScratch, outline_glyf_glyph};
use crate::ot::aat::state::{
    CLASS_EOT, STATE_SOT, StxHeader, advance_state, lookup_u16, lookup_u32,
};
use crate::ot::aat::{MAX_AAT_SUBTABLES, TAG_ANKR, TAG_KERX};
use crate::ot::fallback::NullSink;
use crate::ot::layout::{ATTACH_CURSIVE, ATTACH_MARK, ATTACH_NONE, GlyphInfo};
use crate::sfnt::FontRef;

const SUBTABLE_HEADER_LEN: usize = 12;
const COV_VERTICAL: u32 = 0x8000_0000;
const COV_CROSS_STREAM: u32 = 0x4000_0000;
const COV_BACKWARDS: u32 = 0x1000_0000;
const COV_FORMAT_MASK: u32 = 0x0000_00FF;

const F1_PUSH: u16 = 0x8000;
const F1_DONT_ADVANCE: u16 = 0x4000;
const F1_RESET: u16 = 0x2000;
const F1_STACK_CAP: usize = 8;

const F4_MARK: u16 = 0x8000;
const F4_DONT_ADVANCE: u16 = 0x4000;
const F4_ACTION_OFFSET_MASK: u32 = 0x00FF_FFFF;
const F4_POINT_CACHE_LEN: usize = 32;
const F4_MIN_OUTLINE_DECODES: usize = 16;
const F4_MAX_OUTLINE_DECODES: usize = 256;

const F6_VALUES_ARE_LONG: u32 = 0x0000_0001;

/// Zero-copy AAT `ankr` (anchor point) table reader (v0).
#[derive(Clone, Copy, Debug)]
pub struct Ankr<'a> {
    lookup: &'a [u8],
    glyph_data: &'a [u8],
}

impl<'a> Ankr<'a> {
    /// Parses an `ankr` table from its raw bytes.
    pub fn parse(data: &'a [u8]) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(TAG_ANKR);
        if data.len() < 12 {
            return Err(err);
        }
        if u16_at(data, 0) != Some(0) {
            return Err(FontError::UnsupportedFormat);
        }
        let lookup_off = u32_at(data, 4).ok_or(err)? as usize;
        let glyph_off = u32_at(data, 8).ok_or(err)? as usize;
        Ok(Self {
            lookup: tail_at(data, lookup_off).ok_or(err)?,
            glyph_data: tail_at(data, glyph_off).ok_or(err)?,
        })
    }

    /// Returns anchor `(x, y)` in font units for `(gid, point_index)`, if present.
    pub fn anchor(&self, gid: GlyphId, point_index: u16) -> Option<(i16, i16)> {
        let off = lookup_u16(self.lookup, gid.0)? as usize;
        let entry = tail_at(self.glyph_data, off)?;
        let count = u32_at(entry, 0)?;
        if (point_index as u32) >= count {
            return None;
        }
        let base = 4usize.checked_add((point_index as usize).checked_mul(4)?)?;
        Some((i16_at(entry, base)?, i16_at(entry, base + 2)?))
    }
}

/// Zero-copy AAT `kerx` (extended kerning) table reader (versions 2, 3, and 4).
#[derive(Clone, Copy, Debug)]
pub struct Kerx<'a> {
    data: &'a [u8],
    version: u16,
    n_tables: u32,
}

impl<'a> Kerx<'a> {
    /// Parses a `kerx` table (version 2, 3, or 4) from its raw bytes.
    pub fn parse(data: &'a [u8]) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(TAG_KERX);
        if data.len() < 8 {
            return Err(err);
        }
        let version = u16_at(data, 0).ok_or(err)?;
        if !matches!(version, 2..=4) {
            return Err(FontError::UnsupportedFormat);
        }
        let n_tables = u32_at(data, 4).ok_or(err)?;
        Ok(Self {
            data,
            version,
            n_tables,
        })
    }

    /// Returns the `kerx` table version (`2`, `3`, or `4`).
    #[inline]
    pub const fn version(&self) -> u16 {
        self.version
    }

    /// Returns the declared number of kerning subtables.
    #[inline]
    pub const fn subtable_count(&self) -> u32 {
        self.n_tables
    }

    /// Evaluates horizontal pair kerning across all scalar Format 0, 2, and 6 subtables.
    pub fn pair_value(&self, left: GlyphId, right: GlyphId) -> i32 {
        let mut total = 0i32;
        let mut off = 8usize;
        for _ in 0..(self.n_tables as usize).min(MAX_AAT_SUBTABLES) {
            let (Some(len), Some(cov), Some(tuple_count)) = (
                u32_at(self.data, off).map(|v| v as usize),
                u32_at(self.data, off + 4),
                u32_at(self.data, off + 8),
            ) else {
                break;
            };
            if len < SUBTABLE_HEADER_LEN {
                break;
            }
            let Some(sub) = slice_at(self.data, off, len) else {
                break;
            };
            off = match off.checked_add(len) {
                Some(next) => next,
                None => break,
            };
            if (cov & (COV_VERTICAL | COV_CROSS_STREAM)) != 0 {
                continue;
            }
            let val = match (cov & COV_FORMAT_MASK) as u8 {
                0 if tuple_count == 0 => lookup_format_0(&sub[SUBTABLE_HEADER_LEN..], left, right),
                2 if tuple_count == 0 => lookup_format_2(sub, left, right),
                6 => lookup_format_6(sub, tuple_count, left, right),
                _ => None,
            };
            if let Some(v) = val {
                total = total.saturating_add(v);
            }
        }
        total
    }

    /// Applies applicable horizontal `kerx` subtables to logical-order `glyphs`.
    ///
    /// Format 4 (anchor/control-point attachment) runs whenever `kerx` is applied, while formats
    /// 0, 1, 2, and 6 run only when `apply_kern` is `true`.
    pub(crate) fn apply(
        &self,
        font: &FontRef<'_>,
        ankr: Option<&Ankr<'_>>,
        coords: &[F2Dot14],
        is_rtl: bool,
        kern_at: impl Fn(u32) -> bool,
        glyphs: &mut [GlyphInfo],
        scratch: &mut GlyphScratch,
        budget: &mut usize,
    ) {
        if glyphs.len() < 2 || *budget == 0 {
            return;
        }
        let mut seen_cross_stream = false;
        let mut off = 8usize;
        for _ in 0..(self.n_tables as usize).min(MAX_AAT_SUBTABLES) {
            if *budget == 0 {
                break;
            }
            let (Some(len), Some(cov), Some(tuple_count)) = (
                u32_at(self.data, off).map(|v| v as usize),
                u32_at(self.data, off + 4),
                u32_at(self.data, off + 8),
            ) else {
                break;
            };
            if len < SUBTABLE_HEADER_LEN {
                break;
            }
            let Some(sub) = slice_at(self.data, off, len) else {
                break;
            };
            off = match off.checked_add(len) {
                Some(next) => next,
                None => break,
            };
            if (cov & COV_VERTICAL) != 0 {
                continue;
            }
            let format = (cov & COV_FORMAT_MASK) as u8;
            let cross_stream = (cov & COV_CROSS_STREAM) != 0;
            if !seen_cross_stream && cross_stream {
                seen_cross_stream = true;
                // Match HarfRust `aat/kerx.rs`: logical chain is `-1` for LTR and `+1` for RTL so
                // RTL reversal + chain negation propagates adjustments visually left-to-right.
                let chain = if is_rtl { 1 } else { -1 };
                for g in glyphs.iter_mut() {
                    g.attach_type = ATTACH_CURSIVE;
                    g.attach_chain = chain;
                }
            }
            let reverse = is_rtl != ((cov & COV_BACKWARDS) != 0);
            if reverse {
                flip_glyphs(glyphs);
            }
            let body = &sub[SUBTABLE_HEADER_LEN..];
            match format {
                0 if tuple_count == 0 => {
                    apply_simple(glyphs, cross_stream, &kern_at, |l, r| {
                        lookup_format_0(body, l, r)
                    });
                }
                1 => apply_format_1(body, tuple_count, cross_stream, &kern_at, glyphs, budget),
                2 if tuple_count == 0 => {
                    apply_simple(glyphs, cross_stream, &kern_at, |l, r| {
                        lookup_format_2(sub, l, r)
                    });
                }
                4 => apply_format_4(body, font, ankr, coords, glyphs, scratch, budget),
                6 => {
                    apply_simple(glyphs, cross_stream, &kern_at, |l, r| {
                        lookup_format_6(sub, tuple_count, l, r)
                    });
                }
                _ => {}
            }
            if reverse {
                flip_glyphs(glyphs);
            }
        }
    }
}

fn flip_glyphs(glyphs: &mut [GlyphInfo]) {
    glyphs.reverse();
    for g in glyphs {
        g.attach_chain = -g.attach_chain;
    }
}

fn apply_simple(
    glyphs: &mut [GlyphInfo],
    cross_stream: bool,
    kern_at: &impl Fn(u32) -> bool,
    lookup: impl Fn(GlyphId, GlyphId) -> Option<i32>,
) {
    for i in 0..glyphs.len() - 1 {
        if !kern_at(glyphs[i].cluster) || !kern_at(glyphs[i + 1].cluster) {
            continue;
        }
        let Some(val) = lookup(glyphs[i].gid, glyphs[i + 1].gid) else {
            continue;
        };
        if val == 0 {
            continue;
        }
        if cross_stream {
            glyphs[i + 1].y_offset = val as f32;
        } else {
            glyphs[i].x_advance += val as f32;
        }
    }
}

fn lookup_format_0(body: &[u8], left: GlyphId, right: GlyphId) -> Option<i32> {
    let n_pairs = u32_at(body, 0)? as usize;
    if n_pairs == 0 {
        return None;
    }
    let pairs = slice_at(body, 16, n_pairs.checked_mul(6)?)?;
    let needle = ((left.0 as u32) << 16) | right.0 as u32;
    let mut lo = 0usize;
    let mut hi = n_pairs;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        match u32_at(pairs, mid * 6)?.cmp(&needle) {
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
            Ordering::Equal => return i16_at(pairs, mid * 6 + 4).map(i32::from),
        }
    }
    None
}

/// Format 2 offsets are relative to the full `kerx` subtable (including its 12-byte header).
fn lookup_format_2(sub: &[u8], left: GlyphId, right: GlyphId) -> Option<i32> {
    let body = sub.get(SUBTABLE_HEADER_LEN..)?;
    let left_off = u32_at(body, 4)? as usize;
    let right_off = u32_at(body, 8)? as usize;
    let array_off = u32_at(body, 12)? as usize;
    let left_idx = lookup_u16(tail_at(sub, left_off)?, left.0).unwrap_or(0) as usize;
    let right_idx = lookup_u16(tail_at(sub, right_off)?, right.0).unwrap_or(0) as usize;
    let idx = left_idx.checked_add(right_idx)?;
    i16_at(tail_at(sub, array_off)?, idx.checked_mul(2)?).map(i32::from)
}

/// Format 6 offsets are relative to the full `kerx` subtable (including its 12-byte header).
fn lookup_format_6(sub: &[u8], tuple_count: u32, left: GlyphId, right: GlyphId) -> Option<i32> {
    let body = sub.get(SUBTABLE_HEADER_LEN..)?;
    let flags = u32_at(body, 0)?;
    let row_off = u32_at(body, 8)? as usize;
    let col_off = u32_at(body, 12)? as usize;
    let arr_off = u32_at(body, 16)? as usize;
    let rows = tail_at(sub, row_off)?;
    let cols = tail_at(sub, col_off)?;
    let arr = tail_at(sub, arr_off)?;
    let raw = if (flags & F6_VALUES_ARE_LONG) == 0 {
        let r = lookup_u16(rows, left.0).unwrap_or(0) as usize;
        let c = lookup_u16(cols, right.0).unwrap_or(0) as usize;
        i16_at(arr, r.checked_add(c)?.checked_mul(2)?)? as i32
    } else {
        let r = lookup_u32(rows, left.0).unwrap_or(0) as usize;
        let c = lookup_u32(cols, right.0).unwrap_or(0) as usize;
        i32_at(arr, r.checked_add(c)?.checked_mul(4)?)?
    };
    if tuple_count != 0 {
        let vec_off = u32_at(body, 20)? as usize;
        let vector = tail_at(sub, vec_off)?;
        let byte_off = usize::try_from(raw).ok()? & !1;
        i16_at(vector, byte_off).map(i32::from)
    } else {
        Some(raw)
    }
}

fn apply_format_1(
    body: &[u8],
    tuple_count: u32,
    cross_stream: bool,
    kern_at: &impl Fn(u32) -> bool,
    glyphs: &mut [GlyphInfo],
    budget: &mut usize,
) {
    let Some(stx) = StxHeader::parse(body, 6) else {
        return;
    };
    let Some(values) = u32_at(body, StxHeader::LEN).and_then(|o| tail_at(body, o as usize)) else {
        return;
    };
    let stride = tuple_count.max(1) as usize;
    let mut state = STATE_SOT;
    let mut idx = 0usize;
    let mut stack = [0usize; F1_STACK_CAP];
    let mut depth = 0usize;
    let mut eot_steps = 0u8;

    while *budget > 0 {
        *budget -= 1;
        let is_eot = idx >= glyphs.len();
        let class = if is_eot {
            CLASS_EOT
        } else {
            stx.class_of(glyphs[idx].gid.0)
        };
        let Some((new_state, flags, extra)) = stx.entry(state, class) else {
            break;
        };
        if (flags & F1_RESET) != 0 {
            depth = 0;
        }
        if (flags & F1_PUSH) != 0 && !is_eot {
            if depth == F1_STACK_CAP {
                stack.copy_within(1..F1_STACK_CAP, 0);
                depth -= 1;
            }
            stack[depth] = idx;
            depth += 1;
        }
        let action_idx = u16_at(extra, 0).unwrap_or(0xFFFF);
        if action_idx != 0xFFFF && depth > 0 {
            let mut ai = action_idx as usize;
            let mut last = false;
            while !last && depth > 0 {
                depth -= 1;
                let pos = stack[depth];
                let Some(raw) = ai.checked_mul(2).and_then(|o| i16_at(values, o)) else {
                    break;
                };
                ai = match ai.checked_add(stride) {
                    Some(next) => next,
                    None => break,
                };
                last = (raw & 1) != 0;
                let val = (raw & !1) as i32;
                if pos >= glyphs.len() || !kern_at(glyphs[pos].cluster) {
                    continue;
                }
                if cross_stream {
                    if val == i16::MIN as i32 {
                        glyphs[pos].attach_type = ATTACH_NONE;
                        glyphs[pos].attach_chain = 0;
                        glyphs[pos].y_offset = 0.0;
                    } else if glyphs[pos].attach_type != ATTACH_NONE {
                        glyphs[pos].y_offset += val as f32;
                    }
                } else {
                    glyphs[pos].x_advance += val as f32;
                    glyphs[pos].x_offset += val as f32;
                }
            }
        }
        if !advance_state(
            &mut state,
            &mut idx,
            &mut eot_steps,
            new_state,
            (flags & F1_DONT_ADVANCE) != 0,
            is_eot,
        ) {
            break;
        }
    }
}

fn apply_format_4(
    body: &[u8],
    font: &FontRef<'_>,
    ankr: Option<&Ankr<'_>>,
    coords: &[F2Dot14],
    glyphs: &mut [GlyphInfo],
    scratch: &mut GlyphScratch,
    budget: &mut usize,
) {
    let Some(stx) = StxHeader::parse(body, 6) else {
        return;
    };
    let Some(f4_flags) = u32_at(body, StxHeader::LEN) else {
        return;
    };
    let action_type = (f4_flags >> 30) & 0x3;
    let action_off = (f4_flags & F4_ACTION_OFFSET_MASK) as usize;
    let Some(actions) = tail_at(body, action_off) else {
        return;
    };
    let mut state = STATE_SOT;
    let mut idx = 0usize;
    let mut mark: Option<usize> = None;
    let mut eot_steps = 0u8;
    let mut point_cache = F4PointCache::new(glyphs.len());

    while *budget > 0 {
        *budget -= 1;
        let is_eot = idx >= glyphs.len();
        let class = if is_eot {
            CLASS_EOT
        } else {
            stx.class_of(glyphs[idx].gid.0)
        };
        let Some((new_state, flags, extra)) = stx.entry(state, class) else {
            break;
        };
        let action_idx = u16_at(extra, 0).unwrap_or(0xFFFF);
        if action_idx != 0xFFFF
            && !is_eot
            && let Some(m) = mark
            && m < glyphs.len()
            && let Some(((mx, my), (cx, cy))) = resolve_f4_anchors(
                action_type,
                actions,
                action_idx as usize,
                font,
                ankr,
                coords,
                glyphs[m].gid,
                glyphs[idx].gid,
                scratch,
                &mut point_cache,
                budget,
            )
        {
            glyphs[idx].x_offset = mx - cx;
            glyphs[idx].y_offset = my - cy;
            glyphs[idx].attach_type = ATTACH_MARK;
            glyphs[idx].attach_chain = m as i32 - idx as i32;
        }
        if (flags & F4_MARK) != 0 && !is_eot {
            mark = Some(idx);
        }
        if !advance_state(
            &mut state,
            &mut idx,
            &mut eot_steps,
            new_state,
            (flags & F4_DONT_ADVANCE) != 0,
            is_eot,
        ) {
            break;
        }
    }
}

fn resolve_f4_anchors(
    action_type: u32,
    actions: &[u8],
    action_idx: usize,
    font: &FontRef<'_>,
    ankr: Option<&Ankr<'_>>,
    coords: &[F2Dot14],
    mark_gid: GlyphId,
    curr_gid: GlyphId,
    scratch: &mut GlyphScratch,
    point_cache: &mut F4PointCache,
    budget: &mut usize,
) -> Option<((f32, f32), (f32, f32))> {
    match action_type {
        0 => {
            let base = action_idx.checked_mul(4)?;
            let mark_pt = u16_at(actions, base)?;
            let curr_pt = u16_at(actions, base + 2)?;
            let ma = point_cache.lookup(font, mark_gid, mark_pt, coords, scratch, budget)?;
            let ca = point_cache.lookup(font, curr_gid, curr_pt, coords, scratch, budget)?;
            Some((ma, ca))
        }
        1 => {
            let ankr = ankr?;
            let base = action_idx.checked_mul(4)?;
            let mark_ai = u16_at(actions, base)?;
            let curr_ai = u16_at(actions, base + 2)?;
            let (mx, my) = ankr.anchor(mark_gid, mark_ai).unwrap_or((0, 0));
            let (cx, cy) = ankr.anchor(curr_gid, curr_ai).unwrap_or((0, 0));
            Some(((mx as f32, my as f32), (cx as f32, cy as f32)))
        }
        2 => {
            let base = action_idx.checked_mul(8)?;
            let mx = i16_at(actions, base)? as f32;
            let my = i16_at(actions, base + 2)? as f32;
            let cx = i16_at(actions, base + 4)? as f32;
            let cy = i16_at(actions, base + 6)? as f32;
            Some(((mx, my), (cx, cy)))
        }
        _ => None,
    }
}

type F4CacheEntry = Option<(u16, u16, Option<(f32, f32)>)>;

struct F4PointCache {
    entries: [F4CacheEntry; F4_POINT_CACHE_LEN],
    last_gid: Option<GlyphId>,
    remaining_decodes: usize,
}

impl F4PointCache {
    fn new(glyph_count: usize) -> Self {
        Self {
            entries: [None; F4_POINT_CACHE_LEN],
            last_gid: None,
            remaining_decodes: glyph_count
                .saturating_mul(2)
                .clamp(F4_MIN_OUTLINE_DECODES, F4_MAX_OUTLINE_DECODES),
        }
    }

    fn lookup(
        &mut self,
        font: &FontRef<'_>,
        gid: GlyphId,
        point_index: u16,
        coords: &[F2Dot14],
        scratch: &mut GlyphScratch,
        budget: &mut usize,
    ) -> Option<(f32, f32)> {
        let slot = ((gid.0 as usize).wrapping_mul(31) ^ (point_index as usize))
            & (F4_POINT_CACHE_LEN - 1);
        if let Some((cg, cp, val)) = self.entries[slot]
            && cg == gid.0
            && cp == point_index
        {
            return val;
        }
        if self.last_gid != Some(gid) {
            if self.remaining_decodes == 0 || *budget == 0 {
                return None;
            }
            self.remaining_decodes -= 1;
            self.last_gid = None;
            if outline_glyf_glyph(font, gid, coords, scratch, &mut NullSink).is_err() {
                *budget = budget.saturating_sub(1);
                self.entries[slot] = Some((gid.0, point_index, None));
                return None;
            }
            let cost = scratch.points.len().div_ceil(16).max(1);
            *budget = budget.saturating_sub(cost);
            self.last_gid = Some(gid);
        }
        let val = scratch.points.get(point_index as usize).map(|pt| (pt.x, pt.y));
        self.entries[slot] = Some((gid.0, point_index, val));
        val
    }
}
