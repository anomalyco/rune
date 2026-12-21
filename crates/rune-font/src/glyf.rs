use alloc::vec::Vec;

use crate::be::{
    Cursor, F2Dot14, GlyphId, hypot_f32, i16_at, round_f32, round_f32_to_i32, tags, try_reserve,
    u16_at, u32_at, vec_bytes,
};
use crate::cff::CffScratch;
use crate::error::FontError;
use crate::gvar::{Gvar, GvarInput, GvarScratch, Point};
use crate::hint::HintScratch;
use crate::hvar::Hvar;
use crate::metrics::{Head, Hmtx, Maxp};
use crate::outline::{GlyphMetrics, OutlineSink, compute_bbox, emit_contours, points_x_min};
use crate::sfnt::FontRef;
use crate::var::has_non_zero_coords;

/// Maximum nesting depth permitted when decoding composite TrueType glyphs.
pub const MAX_COMPOSITE_DEPTH: usize = 64;
/// Maximum total component expansions permitted within a single composite glyph.
pub const MAX_COMPOSITE_COMPONENTS: usize = 4096;
/// Maximum total decoded points accumulated across a single glyph outline.
const MAX_GLYF_POINTS: usize = u16::MAX as usize + 1;
/// Maximum total decoded contours accumulated across a single glyph outline.
const MAX_GLYF_CONTOURS: usize = u16::MAX as usize + 1;

const ON_CURVE_POINT: u8 = 0x01;
const X_SHORT_VECTOR: u8 = 0x02;
const Y_SHORT_VECTOR: u8 = 0x04;
const REPEAT_FLAG: u8 = 0x08;
const X_IS_SAME_OR_POSITIVE: u8 = 0x10;
const Y_IS_SAME_OR_POSITIVE: u8 = 0x20;

const ARG_1_AND_2_ARE_WORDS: u16 = 0x0001;
const ARGS_ARE_XY_VALUES: u16 = 0x0002;
const ROUND_XY_TO_GRID: u16 = 0x0004;
const WE_HAVE_A_SCALE: u16 = 0x0008;
const MORE_COMPONENTS: u16 = 0x0020;
const WE_HAVE_AN_X_AND_Y_SCALE: u16 = 0x0040;
const WE_HAVE_A_TWO_BY_TWO: u16 = 0x0080;
const USE_MY_METRICS: u16 = 0x0200;
const SCALED_COMPONENT_OFFSET: u16 = 0x0800;
const UNSCALED_COMPONENT_OFFSET: u16 = 0x1000;

#[derive(Clone, Copy, Debug)]
enum ComponentOffset {
    Xy { dx: f32, dy: f32, round: bool },
    MatchedPoints { parent: u16, child: u16 },
}

#[derive(Clone, Copy, Debug)]
struct Component {
    gid: GlyphId,
    offset: ComponentOffset,
    /// OpenType 2x2 matrix in stream order `(xscale, scale01, scale10, yscale)`.
    xx: f32,
    yx: f32,
    xy: f32,
    yy: f32,
    have_xform: bool,
    use_my_metrics: bool,
}

#[derive(Clone, Copy, Debug)]
struct LoadedGlyph {
    advance: f32,
    lsb: f32,
    /// Unscaled horizontal origin of TrueType phantom point 0: `(xMin - lsb) + gvar pp0.dx`.
    pp0_x: f32,
}

/// Reusable scratch storage enabling zero-allocation glyph outline decoding after warmup.
#[derive(Clone, Debug, Default)]
pub struct GlyphScratch {
    pub(crate) points: Vec<Point>,
    pub(crate) contour_ends: Vec<usize>,
    pub(crate) local_contour_ends: Vec<u16>,
    pub(crate) flags: Vec<u8>,
    components: Vec<Component>,
    pub(crate) gvar: GvarScratch,
    pub(crate) cff: CffScratch,
    pub(crate) hint: HintScratch,
}

impl GlyphScratch {
    /// Creates an empty scratch buffer with zero initial heap allocations.
    #[inline]
    pub const fn new() -> Self {
        Self {
            points: Vec::new(),
            contour_ends: Vec::new(),
            local_contour_ends: Vec::new(),
            flags: Vec::new(),
            components: Vec::new(),
            gvar: GvarScratch::new(),
            cff: CffScratch::new(),
            hint: HintScratch::new(),
        }
    }

    /// Runs `f` with this buffer's CFF1 descriptor cache scoped to immutable font-face identity
    /// `(id, index)`, restoring the previous identity on return or unwind.
    ///
    /// Callers must guarantee that `(id, index)` uniquely identifies immutable font bytes (for
    /// example a monotonic blob ID and TTC face index); distinct or mutated font data must use a
    /// distinct identity or call outline APIs outside this scope. Clones made inside `f` do not
    /// inherit the active scope.
    #[inline]
    pub fn with_font_id<R>(&mut self, id: u64, index: u32, f: impl FnOnce(&mut Self) -> R) -> R {
        struct FontIdGuard<'a> {
            scratch: &'a mut GlyphScratch,
            prev: Option<(u64, u32)>,
        }
        impl Drop for FontIdGuard<'_> {
            #[inline]
            fn drop(&mut self) {
                self.scratch.cff.active_font = self.prev;
            }
        }
        let prev = core::mem::replace(&mut self.cff.active_font, Some((id, index)));
        let mut guard = FontIdGuard { scratch: self, prev };
        f(guard.scratch)
    }

    /// Returns the total heap capacity in bytes retained by this scratch buffer's internal `Vec`s.
    #[inline]
    pub fn allocated_bytes(&self) -> usize {
        let Self {
            points,
            contour_ends,
            local_contour_ends,
            flags,
            components,
            gvar,
            cff,
            hint,
        } = self;
        vec_bytes(points)
            .saturating_add(vec_bytes(contour_ends))
            .saturating_add(vec_bytes(local_contour_ends))
            .saturating_add(vec_bytes(flags))
            .saturating_add(vec_bytes(components))
            .saturating_add(gvar.allocated_bytes())
            .saturating_add(cff.allocated_bytes())
            .saturating_add(hint.allocated_bytes())
    }

    fn reset(&mut self) {
        self.points.clear();
        self.contour_ends.clear();
        self.local_contour_ends.clear();
        self.flags.clear();
        self.components.clear();
    }
}

struct OutlineCtx<'a> {
    head: Head,
    maxp: Maxp,
    hmtx: Hmtx<'a>,
    loca: &'a [u8],
    glyf: &'a [u8],
    hvar: Option<Hvar<'a>>,
    gvar: Option<Gvar<'a>>,
    coords: &'a [F2Dot14],
    varied: bool,
    visited_components: usize,
}

impl<'a> OutlineCtx<'a> {
    fn from_font(font: &FontRef<'a>, coords: &'a [F2Dot14]) -> Result<Self, FontError> {
        let head = font.head()?;
        let maxp = font.maxp()?;
        let hhea = font.hhea()?;
        let hmtx = Hmtx::parse(
            font.expect_table(tags::HMTX)?,
            hhea.number_of_h_metrics,
            maxp.num_glyphs,
        )?;
        let loca = font.expect_table(tags::LOCA)?;
        let glyf = font.expect_table(tags::GLYF)?;
        let varied = has_non_zero_coords(coords);
        let hvar = if varied { font.hvar()? } else { None };
        let gvar = if varied { font.gvar()? } else { None };
        Ok(Self {
            head,
            maxp,
            hmtx,
            loca,
            glyf,
            hvar,
            gvar,
            coords,
            varied,
            visited_components: 0,
        })
    }

    fn glyph_slice(&self, gid: GlyphId) -> Result<&'a [u8], FontError> {
        if gid.0 >= self.maxp.num_glyphs {
            return Err(FontError::InvalidGlyphId);
        }
        let loca_err = FontError::InvalidTable(tags::LOCA);
        let idx = gid.0 as usize;
        let (start, end) = if self.head.is_long_loca() {
            (
                u32_at(self.loca, idx.checked_mul(4).ok_or(FontError::Overflow)?)
                    .ok_or(loca_err)? as usize,
                u32_at(self.loca, (idx + 1).checked_mul(4).ok_or(FontError::Overflow)?)
                    .ok_or(loca_err)? as usize,
            )
        } else {
            (
                u16_at(self.loca, idx.checked_mul(2).ok_or(FontError::Overflow)?)
                    .ok_or(loca_err)? as usize
                    * 2,
                u16_at(self.loca, (idx + 1).checked_mul(2).ok_or(FontError::Overflow)?)
                    .ok_or(loca_err)? as usize
                    * 2,
            )
        };
        if end < start || end > self.glyf.len() {
            return Err(loca_err);
        }
        if start == end {
            return Ok(&[]);
        }
        self.glyf
            .get(start..end)
            .ok_or(FontError::InvalidTable(tags::GLYF))
    }

    fn resolve_metrics(
        &self,
        gid: GlyphId,
        pp0_dx: f32,
        pp1_dx: f32,
        shifted_x_min: Option<f32>,
        orig_x_min: i16,
    ) -> Result<LoadedGlyph, FontError> {
        let (base_adv, base_lsb) = self
            .hmtx
            .h_metrics(gid)
            .ok_or(FontError::InvalidGlyphId)?;
        let advance = if let Some(hvar) = self.hvar {
            base_adv as f32 + hvar.advance_delta(gid, self.coords)
        } else {
            base_adv as f32 + (pp1_dx - pp0_dx)
        };
        let lsb = if let Some(delta) = self.hvar.and_then(|h| h.lsb_delta(gid, self.coords)) {
            base_lsb as f32 + delta
        } else if self.varied && self.gvar.is_some() {
            if let Some(new_min) = shifted_x_min {
                new_min - (orig_x_min as f32 - base_lsb as f32)
            } else {
                base_lsb as f32 - pp0_dx
            }
        } else {
            base_lsb as f32
        };
        // Include the static phantom-point 0 origin `xMin - lsb` (matching
        // `skrifa-0.44.0/src/outline/glyf/mod.rs:541,1064` and `outline.rs:142-147`).
        let pp0_x = (i32::from(orig_x_min) - i32::from(base_lsb)) as f32 + pp0_dx;
        Ok(LoadedGlyph {
            advance,
            lsb,
            pp0_x,
        })
    }

    fn load_empty(
        &mut self,
        gid: GlyphId,
        orig_x_min: i16,
        scratch: &mut GlyphScratch,
    ) -> Result<LoadedGlyph, FontError> {
        let (pp0_dx, pp1_dx) = if let Some(gvar) = self.gvar {
            let input = GvarInput {
                gid,
                coords: self.coords,
                point_count: 0,
                orig_points: &[],
                contour_ends: &[],
            };
            if gvar.compute_deltas(&input, &mut scratch.gvar)? {
                (scratch.gvar.total_dx[0], scratch.gvar.total_dx[1])
            } else {
                (0.0, 0.0)
            }
        } else {
            (0.0, 0.0)
        };
        self.resolve_metrics(gid, pp0_dx, pp1_dx, None, orig_x_min)
    }

    fn load_glyph(
        &mut self,
        gid: GlyphId,
        depth: usize,
        scratch: &mut GlyphScratch,
    ) -> Result<LoadedGlyph, FontError> {
        if depth >= MAX_COMPOSITE_DEPTH {
            return Err(FontError::CompositeDepthExceeded);
        }
        let slice = self.glyph_slice(gid)?;
        if slice.is_empty() {
            return self.load_empty(gid, 0, scratch);
        }
        let err = FontError::InvalidTable(tags::GLYF);
        if slice.len() < 10 {
            return Err(err);
        }
        let num_contours = i16_at(slice, 0).ok_or(err)?;
        let orig_x_min = i16_at(slice, 2).ok_or(err)?;
        if num_contours == 0 {
            return self.load_empty(gid, orig_x_min, scratch);
        }
        let body = Cursor::at(slice, 10)?;
        if num_contours > 0 {
            self.load_simple(gid, num_contours as usize, orig_x_min, body, scratch)
        } else {
            self.load_composite(gid, orig_x_min, body, depth, scratch)
        }
    }

    fn load_simple(
        &mut self,
        gid: GlyphId,
        num_contours: usize,
        orig_x_min: i16,
        mut cur: Cursor<'_>,
        scratch: &mut GlyphScratch,
    ) -> Result<LoadedGlyph, FontError> {
        let err = FontError::InvalidTable(tags::GLYF);
        let point_base = scratch.points.len();
        if num_contours > MAX_GLYF_CONTOURS.saturating_sub(scratch.contour_ends.len()) {
            return Err(FontError::Overflow);
        }
        scratch.local_contour_ends.clear();
        try_reserve(&mut scratch.local_contour_ends, num_contours)?;
        try_reserve(&mut scratch.contour_ends, num_contours)?;

        let mut prev_end: Option<u16> = None;
        for _ in 0..num_contours {
            let end = cur.read_u16().map_err(|_| err)?;
            if let Some(prev) = prev_end && end <= prev {
                return Err(err);
            }
            prev_end = Some(end);
            scratch.local_contour_ends.push(end);
            scratch.contour_ends.push(point_base + end as usize);
        }
        let num_points = prev_end.map_or(0, |e| e as usize + 1);
        if num_points > MAX_GLYF_POINTS.saturating_sub(point_base) {
            return Err(FontError::Overflow);
        }
        let instr_len = cur.read_u16().map_err(|_| err)? as usize;
        cur.skip(instr_len).map_err(|_| err)?;

        scratch.flags.clear();
        try_reserve(&mut scratch.flags, num_points)?;
        while scratch.flags.len() < num_points {
            let flag = cur.read_u8().map_err(|_| err)?;
            scratch.flags.push(flag);
            if (flag & REPEAT_FLAG) != 0 {
                let repeat = cur.read_u8().map_err(|_| err)? as usize;
                if scratch.flags.len() + repeat > num_points {
                    return Err(err);
                }
                scratch.flags.resize(scratch.flags.len() + repeat, flag);
            }
        }

        try_reserve(&mut scratch.points, num_points)?;
        let mut x = 0i32;
        for &flag in &scratch.flags {
            let dx = if (flag & X_SHORT_VECTOR) != 0 {
                let v = cur.read_u8().map_err(|_| err)? as i32;
                if (flag & X_IS_SAME_OR_POSITIVE) != 0 { v } else { -v }
            } else if (flag & X_IS_SAME_OR_POSITIVE) != 0 {
                0
            } else {
                cur.read_i16().map_err(|_| err)? as i32
            };
            x = x.wrapping_add(dx);
            scratch.points.push(Point {
                x: x as f32,
                y: 0.0,
                on_curve: (flag & ON_CURVE_POINT) != 0,
            });
        }

        let mut y = 0i32;
        for (i, &flag) in scratch.flags.iter().enumerate() {
            let dy = if (flag & Y_SHORT_VECTOR) != 0 {
                let v = cur.read_u8().map_err(|_| err)? as i32;
                if (flag & Y_IS_SAME_OR_POSITIVE) != 0 { v } else { -v }
            } else if (flag & Y_IS_SAME_OR_POSITIVE) != 0 {
                0
            } else {
                cur.read_i16().map_err(|_| err)? as i32
            };
            y = y.wrapping_add(dy);
            scratch.points[point_base + i].y = y as f32;
        }

        let (mut pp0_dx, mut pp1_dx) = (0.0f32, 0.0f32);
        if let Some(gvar) = self.gvar {
            let input = GvarInput {
                gid,
                coords: self.coords,
                point_count: num_points,
                orig_points: &scratch.points[point_base..point_base + num_points],
                contour_ends: &scratch.local_contour_ends,
            };
            if gvar.compute_deltas(&input, &mut scratch.gvar)? {
                pp0_dx = scratch.gvar.total_dx[num_points];
                pp1_dx = scratch.gvar.total_dx[num_points + 1];
                for i in 0..num_points {
                    let pt = &mut scratch.points[point_base + i];
                    pt.x += scratch.gvar.total_dx[i];
                    pt.y += scratch.gvar.total_dy[i];
                }
            }
        }
        let shifted_min =
            points_x_min(&scratch.points[point_base..point_base + num_points]).map(|m| m - pp0_dx);
        self.resolve_metrics(gid, pp0_dx, pp1_dx, shifted_min, orig_x_min)
    }

    fn load_composite(
        &mut self,
        gid: GlyphId,
        orig_x_min: i16,
        mut cur: Cursor<'_>,
        depth: usize,
        scratch: &mut GlyphScratch,
    ) -> Result<LoadedGlyph, FontError> {
        let err = FontError::InvalidTable(tags::GLYF);
        let point_base = scratch.points.len();
        let comp_base = scratch.components.len();

        loop {
            self.visited_components += 1;
            if self.visited_components > MAX_COMPOSITE_COMPONENTS {
                return Err(FontError::CompositeDepthExceeded);
            }
            let flags = cur.read_u16().map_err(|_| err)?;
            let comp_gid = GlyphId(cur.read_u16().map_err(|_| err)?);
            let round = (flags & ROUND_XY_TO_GRID) != 0;
            let mut offset = match (
                (flags & ARG_1_AND_2_ARE_WORDS) != 0,
                (flags & ARGS_ARE_XY_VALUES) != 0,
            ) {
                (true, true) => ComponentOffset::Xy {
                    dx: cur.read_i16().map_err(|_| err)? as f32,
                    dy: cur.read_i16().map_err(|_| err)? as f32,
                    round,
                },
                (false, true) => ComponentOffset::Xy {
                    dx: cur.read_i8().map_err(|_| err)? as f32,
                    dy: cur.read_i8().map_err(|_| err)? as f32,
                    round,
                },
                (true, false) => ComponentOffset::MatchedPoints {
                    parent: cur.read_u16().map_err(|_| err)?,
                    child: cur.read_u16().map_err(|_| err)?,
                },
                (false, false) => ComponentOffset::MatchedPoints {
                    parent: cur.read_u8().map_err(|_| err)? as u16,
                    child: cur.read_u8().map_err(|_| err)? as u16,
                },
            };
            let (xx, yx, xy, yy, have_xform) = if (flags & WE_HAVE_A_SCALE) != 0 {
                let s = cur.read_f2dot14().map_err(|_| err)?.to_f32();
                (s, 0.0, 0.0, s, true)
            } else if (flags & WE_HAVE_AN_X_AND_Y_SCALE) != 0 {
                let sx = cur.read_f2dot14().map_err(|_| err)?.to_f32();
                let sy = cur.read_f2dot14().map_err(|_| err)?.to_f32();
                (sx, 0.0, 0.0, sy, true)
            } else if (flags & WE_HAVE_A_TWO_BY_TWO) != 0 {
                let xx = cur.read_f2dot14().map_err(|_| err)?.to_f32();
                let yx = cur.read_f2dot14().map_err(|_| err)?.to_f32();
                let xy = cur.read_f2dot14().map_err(|_| err)?.to_f32();
                let yy = cur.read_f2dot14().map_err(|_| err)?.to_f32();
                (xx, yx, xy, yy, true)
            } else {
                (1.0, 0.0, 0.0, 1.0, false)
            };
            // Scale unvaried XY offsets by basis magnitudes before adding gvar deltas (matching skrifa).
            if have_xform
                && (flags & (SCALED_COMPONENT_OFFSET | UNSCALED_COMPONENT_OFFSET))
                    == SCALED_COMPONENT_OFFSET
                && let ComponentOffset::Xy { dx, dy, .. } = &mut offset
            {
                *dx *= hypot_f32(xx, xy);
                *dy *= hypot_f32(yx, yy);
            }
            try_reserve(&mut scratch.components, 1)?;
            scratch.components.push(Component {
                gid: comp_gid,
                offset,
                xx,
                yx,
                xy,
                yy,
                have_xform,
                use_my_metrics: (flags & USE_MY_METRICS) != 0,
            });
            if (flags & MORE_COMPONENTS) == 0 {
                break;
            }
        }

        let comp_end = scratch.components.len();
        let num_comps = comp_end - comp_base;
        let (mut pp0_dx, mut pp1_dx) = (0.0f32, 0.0f32);
        if let Some(gvar) = self.gvar {
            let input = GvarInput {
                gid,
                coords: self.coords,
                point_count: num_comps,
                orig_points: &[],
                contour_ends: &[],
            };
            if gvar.compute_deltas(&input, &mut scratch.gvar)? {
                pp0_dx = scratch.gvar.total_dx[num_comps];
                pp1_dx = scratch.gvar.total_dx[num_comps + 1];
                for i in 0..num_comps {
                    if let ComponentOffset::Xy { dx, dy, .. } =
                        &mut scratch.components[comp_base + i].offset
                    {
                        *dx += scratch.gvar.total_dx[i];
                        *dy += scratch.gvar.total_dy[i];
                    }
                }
            }
        }

        let mut selected: Option<LoadedGlyph> = None;
        for ci in comp_base..comp_end {
            let comp = scratch.components[ci];
            let child_base = scratch.points.len();
            let child = self.load_glyph(comp.gid, depth + 1, scratch)?;
            if comp.use_my_metrics {
                selected = Some(child);
            }
            if comp.have_xform {
                for pt in &mut scratch.points[child_base..] {
                    let nx = comp.xx * pt.x + comp.xy * pt.y;
                    let ny = comp.yx * pt.x + comp.yy * pt.y;
                    pt.x = nx;
                    pt.y = ny;
                }
            }
            let (tx, ty) = match comp.offset {
                ComponentOffset::Xy { dx, dy, round } => {
                    if round { (round_f32(dx), round_f32(dy)) } else { (dx, dy) }
                }
                ComponentOffset::MatchedPoints { parent, child } => {
                    let p_idx = point_base + parent as usize;
                    let c_idx = child_base + child as usize;
                    if p_idx >= child_base || c_idx >= scratch.points.len() {
                        return Err(err);
                    }
                    (
                        scratch.points[p_idx].x - scratch.points[c_idx].x,
                        scratch.points[p_idx].y - scratch.points[c_idx].y,
                    )
                }
            };
            if tx != 0.0 || ty != 0.0 {
                for pt in &mut scratch.points[child_base..] {
                    pt.x += tx;
                    pt.y += ty;
                }
            }
        }
        scratch.components.truncate(comp_base);

        if let Some(over) = selected {
            return Ok(over);
        }
        let shifted_min = points_x_min(&scratch.points[point_base..]).map(|m| m - pp0_dx);
        self.resolve_metrics(gid, pp0_dx, pp1_dx, shifted_min, orig_x_min)
    }
}

/// Computes `gvar` phantom-point-varied advances for ASCII glyphs when `HVAR` is absent.
pub(crate) fn apply_gvar_ascii_advances(
    font: &FontRef<'_>,
    gids: &[u16; 128],
    coords: &[F2Dot14],
    advances: &mut [i16; 128],
) -> Result<(), FontError> {
    let mut ctx = OutlineCtx::from_font(font, coords)?;
    let mut scratch = GlyphScratch::new();
    let mut notdef: Option<i16> = None;
    for b in 0..128 {
        let g = GlyphId(gids[b]);
        if g.0 >= ctx.maxp.num_glyphs {
            continue;
        }
        if g.0 == 0 && let Some(cached) = notdef {
            advances[b] = cached;
            continue;
        }
        scratch.reset();
        ctx.visited_components = 0;
        let adv = round_f32_to_i32(ctx.load_glyph(g, 0, &mut scratch)?.advance)
            .clamp(0, i16::MAX as i32) as i16;
        if g.0 == 0 {
            notdef = Some(adv);
        }
        advances[b] = adv;
    }
    Ok(())
}

/// Computes `gvar` phantom-point-varied advances for shaped glyphs when `HVAR` is absent.
pub(crate) fn apply_gvar_glyph_advances(
    font: &FontRef<'_>,
    glyphs: &mut [crate::ot::layout::GlyphInfo],
    coords: &[F2Dot14],
    scratch: &mut GlyphScratch,
) -> Result<(), FontError> {
    let mut ctx = OutlineCtx::from_font(font, coords)?;
    for g in glyphs {
        if g.gid.0 < ctx.maxp.num_glyphs {
            scratch.reset();
            ctx.visited_components = 0;
            g.x_advance = ctx.load_glyph(g.gid, 0, scratch)?.advance;
        }
    }
    Ok(())
}

/// Emits the TrueType outline of `gid` in unscaled font units (y-up) at `coords`.
#[inline(never)]
pub(crate) fn outline_glyf_glyph(
    font: &FontRef<'_>,
    gid: GlyphId,
    coords: &[F2Dot14],
    scratch: &mut GlyphScratch,
    sink: &mut dyn OutlineSink,
) -> Result<GlyphMetrics, FontError> {
    scratch.reset();
    let mut ctx = OutlineCtx::from_font(font, coords)?;
    let loaded = ctx.load_glyph(gid, 0, scratch)?;
    if loaded.pp0_x != 0.0 {
        for pt in &mut scratch.points {
            pt.x -= loaded.pp0_x;
        }
    }
    let bbox = compute_bbox(&scratch.points);
    emit_contours(&scratch.points, &scratch.contour_ends, sink);
    Ok(GlyphMetrics {
        advance_width: loaded.advance,
        lsb: loaded.lsb,
        bbox,
    })
}