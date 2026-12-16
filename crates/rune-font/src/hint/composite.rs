use crate::be::{Cursor, GlyphId, round_f32_to_i32, tags, try_reserve};
use crate::error::FontError;
use crate::glyf::{GlyphScratch, MAX_COMPOSITE_COMPONENTS};
use crate::gvar::{GvarInput, PHANTOM_POINTS};
use crate::hint::HintError;
use crate::hint::glyph::{HintLoader, run_glyph_vm};
use crate::hint::math::{F26Dot6, Point26, PointI32, mul_16dot16, scale_funit};
use crate::hint::zone::TOUCH_BOTH;

const ARG_1_AND_2_ARE_WORDS: u16 = 0x0001;
const ARGS_ARE_XY_VALUES: u16 = 0x0002;
const ROUND_XY_TO_GRID: u16 = 0x0004;
const WE_HAVE_A_SCALE: u16 = 0x0008;
const MORE_COMPONENTS: u16 = 0x0020;
const WE_HAVE_AN_X_AND_Y_SCALE: u16 = 0x0040;
const WE_HAVE_A_TWO_BY_TWO: u16 = 0x0080;
const WE_HAVE_INSTRUCTIONS: u16 = 0x0100;
const USE_MY_METRICS: u16 = 0x0200;
const SCALED_COMPONENT_OFFSET: u16 = 0x0800;
const UNSCALED_COMPONENT_OFFSET: u16 = 0x1000;

#[derive(Clone, Copy, Debug)]
pub(crate) enum HintCompOffset {
    Xy { dx: i32, dy: i32, round: bool },
    MatchedPoints { parent: u16, child: u16 },
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct HintComponent {
    pub gid: GlyphId,
    pub offset: HintCompOffset,
    pub xx: i32,
    pub yx: i32,
    pub xy: i32,
    pub yy: i32,
    pub have_xform: bool,
    pub scaled_offset: bool,
    pub use_my_metrics: bool,
}

impl HintLoader<'_> {
    pub(super) fn load_composite(
        &mut self,
        gid: GlyphId,
        mut cur: Cursor<'_>,
        depth: usize,
        scratch: &mut GlyphScratch,
    ) -> Result<(), HintError> {
        let err = FontError::InvalidTable(tags::GLYF);
        let point_base = scratch.hint.out_scaled.len();
        let contour_base = scratch.hint.out_contours.len();
        let comp_base = scratch.hint.components.len();
        let mut have_instructions = false;

        loop {
            self.visited_components += 1;
            if self.visited_components > MAX_COMPOSITE_COMPONENTS {
                return Err(FontError::CompositeDepthExceeded.into());
            }
            let flags = cur.read_u16().map_err(|_| err)?;
            let comp_gid = GlyphId(cur.read_u16().map_err(|_| err)?);
            let round = (flags & ROUND_XY_TO_GRID) != 0;
            let offset = match (
                (flags & ARG_1_AND_2_ARE_WORDS) != 0,
                (flags & ARGS_ARE_XY_VALUES) != 0,
            ) {
                (true, true) => HintCompOffset::Xy {
                    dx: cur.read_i16().map_err(|_| err)? as i32,
                    dy: cur.read_i16().map_err(|_| err)? as i32,
                    round,
                },
                (false, true) => HintCompOffset::Xy {
                    dx: cur.read_i8().map_err(|_| err)? as i32,
                    dy: cur.read_i8().map_err(|_| err)? as i32,
                    round,
                },
                (true, false) => HintCompOffset::MatchedPoints {
                    parent: cur.read_u16().map_err(|_| err)?,
                    child: cur.read_u16().map_err(|_| err)?,
                },
                (false, false) => HintCompOffset::MatchedPoints {
                    parent: cur.read_u8().map_err(|_| err)? as u16,
                    child: cur.read_u8().map_err(|_| err)? as u16,
                },
            };
            let (xx, yx, xy, yy, have_xform) = if (flags & WE_HAVE_A_SCALE) != 0 {
                let s = (cur.read_i16().map_err(|_| err)? as i32) << 2;
                (s, 0, 0, s, true)
            } else if (flags & WE_HAVE_AN_X_AND_Y_SCALE) != 0 {
                let sx = (cur.read_i16().map_err(|_| err)? as i32) << 2;
                let sy = (cur.read_i16().map_err(|_| err)? as i32) << 2;
                (sx, 0, 0, sy, true)
            } else if (flags & WE_HAVE_A_TWO_BY_TWO) != 0 {
                let xx = (cur.read_i16().map_err(|_| err)? as i32) << 2;
                let yx = (cur.read_i16().map_err(|_| err)? as i32) << 2;
                let xy = (cur.read_i16().map_err(|_| err)? as i32) << 2;
                let yy = (cur.read_i16().map_err(|_| err)? as i32) << 2;
                (xx, yx, xy, yy, true)
            } else {
                (1 << 16, 0, 0, 1 << 16, false)
            };
            have_instructions |= (flags & WE_HAVE_INSTRUCTIONS) != 0;
            let scaled_offset = (flags & (SCALED_COMPONENT_OFFSET | UNSCALED_COMPONENT_OFFSET))
                == SCALED_COMPONENT_OFFSET;
            try_reserve(&mut scratch.hint.components, 1)?;
            scratch.hint.components.push(HintComponent {
                gid: comp_gid,
                offset,
                xx,
                yx,
                xy,
                yy,
                have_xform,
                scaled_offset,
                use_my_metrics: (flags & USE_MY_METRICS) != 0,
            });
            if (flags & MORE_COMPONENTS) == 0 {
                break;
            }
        }

        let ins = if have_instructions && cur.remaining() >= 2 {
            let len = cur.read_u16().map_err(|_| err)? as usize;
            cur.read_bytes(len).map_err(|_| err)?
        } else {
            &[]
        };

        let comp_end = scratch.hint.components.len();
        let num_comps = comp_end - comp_base;
        let delta_base = scratch.hint.comp_deltas.len();
        let mut have_deltas = false;
        if let Some(gvar) = self.gvar {
            let input = GvarInput {
                gid,
                coords: self.instance.coords(),
                point_count: num_comps,
                orig_points: &[],
                contour_ends: &[],
            };
            if gvar.compute_deltas(&input, &mut scratch.gvar)? {
                have_deltas = true;
                try_reserve(&mut scratch.hint.comp_deltas, num_comps)?;
                for i in 0..num_comps {
                    let dx = round_f32_to_i32(scratch.gvar.total_dx.get(i).copied().unwrap_or(0.0));
                    let dy = round_f32_to_i32(scratch.gvar.total_dy.get(i).copied().unwrap_or(0.0));
                    scratch.hint.comp_deltas.push((dx, dy));
                }
                let apply_h_gvar = self.hvar.is_none();
                for i in 0..PHANTOM_POINTS {
                    if i < 2 && !apply_h_gvar {
                        continue;
                    }
                    let dx = round_f32_to_i32(
                        scratch
                            .gvar
                            .total_dx
                            .get(num_comps + i)
                            .copied()
                            .unwrap_or(0.0),
                    );
                    let dy = round_f32_to_i32(
                        scratch
                            .gvar
                            .total_dy
                            .get(num_comps + i)
                            .copied()
                            .unwrap_or(0.0),
                    );
                    self.phantom[i].x.0 = self.phantom[i].x.0.wrapping_add(dx);
                    self.phantom[i].y.0 = self.phantom[i].y.0.wrapping_add(dy);
                }
                if apply_h_gvar {
                    let pp0_dx = scratch.gvar.total_dx.get(num_comps).copied().unwrap_or(0.0);
                    let pp1_dx = scratch.gvar.total_dx.get(num_comps + 1).copied().unwrap_or(0.0);
                    self.linear_advance += pp1_dx - pp0_dx;
                }
            }
        }

        let scale = self.instance.scale();
        for p in &mut self.phantom {
            *p = Point26::new(scale_funit(p.x.0, scale), scale_funit(p.y.0, scale));
        }

        let mut have_use_my_metrics = false;
        for ci in 0..num_comps {
            let comp = scratch.hint.components[comp_base + ci];
            let saved_phantom = self.phantom;
            let saved_linear = self.linear_advance;
            let child_base = scratch.hint.out_scaled.len();
            self.load_glyph(comp.gid, depth + 1, scratch)?;
            if comp.use_my_metrics && !have_use_my_metrics {
                have_use_my_metrics = true;
            } else {
                self.phantom = saved_phantom;
                self.linear_advance = saved_linear;
            }
            if comp.have_xform {
                for pt in &mut scratch.hint.out_scaled[child_base..] {
                    let nx =
                        mul_16dot16(pt.x.0, comp.xx).wrapping_add(mul_16dot16(pt.y.0, comp.xy));
                    let ny =
                        mul_16dot16(pt.x.0, comp.yx).wrapping_add(mul_16dot16(pt.y.0, comp.yy));
                    *pt = Point26::new(F26Dot6(nx), F26Dot6(ny));
                }
            }
            let (tx, ty) = match comp.offset {
                HintCompOffset::Xy {
                    mut dx,
                    mut dy,
                    round,
                } => {
                    if comp.have_xform && comp.scaled_offset {
                        dx = mul_16dot16(dx, hypot_16(comp.xx, comp.xy));
                        dy = mul_16dot16(dy, hypot_16(comp.yy, comp.yx));
                    }
                    if have_deltas {
                        let (ddx, ddy) = scratch.hint.comp_deltas[delta_base + ci];
                        dx = dx.wrapping_add(ddx);
                        dy = dy.wrapping_add(ddy);
                    }
                    let ox = scale_funit(dx, scale);
                    let mut oy = scale_funit(dy, scale);
                    if round && self.instance.is_enabled() {
                        // Matches FreeType/skrifa: round only Y for hinted component offsets.
                        oy = oy.round();
                    }
                    (ox, oy)
                }
                HintCompOffset::MatchedPoints { parent, child } => {
                    let p_idx = point_base + parent as usize;
                    let c_idx = child_base + child as usize;
                    if p_idx >= child_base || c_idx >= scratch.hint.out_scaled.len() {
                        return Err(err.into());
                    }
                    let bp = scratch.hint.out_scaled[p_idx];
                    let cp = scratch.hint.out_scaled[c_idx];
                    (bp.x - cp.x, bp.y - cp.y)
                }
            };
            if tx != F26Dot6::ZERO || ty != F26Dot6::ZERO {
                for pt in &mut scratch.hint.out_scaled[child_base..] {
                    pt.x += tx;
                    pt.y += ty;
                }
            }
        }
        scratch.hint.components.truncate(comp_base);
        scratch.hint.comp_deltas.truncate(delta_base);

        if self.instance.is_enabled() && !ins.is_empty() {
            let count = scratch.hint.out_scaled.len() - point_base;
            let total = count + PHANTOM_POINTS;
            let h = &mut scratch.hint;
            h.glyph.resize_zero(total)?;
            h.glyph.cur[..count].copy_from_slice(&h.out_scaled[point_base..]);
            h.glyph.cur[count..total].copy_from_slice(&self.phantom);
            h.glyph.orig.copy_from_slice(&h.glyph.cur);
            for i in 0..total {
                let p = h.glyph.cur[i];
                h.glyph.unscaled[i] = PointI32::new(p.x.0, p.y.0);
            }
            for i in 0..count {
                h.glyph.tags[i] = h.out_tags[point_base + i] & !TOUCH_BOTH;
            }
            for p in &mut h.glyph.cur[count..total] {
                *p = p.round();
            }
            let c_len = h.out_contours.len() - contour_base;
            try_reserve(&mut h.glyph.contours, c_len)?;
            let base_u16 = point_base as u16;
            for i in contour_base..h.out_contours.len() {
                h.glyph.contours.push(h.out_contours[i] - base_u16);
            }
            let update_phantom = run_glyph_vm(
                self.instance,
                self.fpgm,
                self.prep,
                ins,
                true,
                &mut self.remaining_instructions,
                &mut scratch.hint,
            )?;
            scratch.hint.out_scaled[point_base..]
                .copy_from_slice(&scratch.hint.glyph.cur[..count]);
            scratch.hint.out_tags[point_base..]
                .copy_from_slice(&scratch.hint.glyph.tags[..count]);
            if update_phantom {
                self.phantom
                    .copy_from_slice(&scratch.hint.glyph.cur[count..total]);
            }
        }
        Ok(())
    }
}

/// FreeType's alpha-max-beta-min approximation for `SCALED_COMPONENT_OFFSET` in 16.16.
#[inline]
fn hypot_16(a: i32, b: i32) -> i32 {
    let aa = a.wrapping_abs();
    let bb = b.wrapping_abs();
    if aa > bb {
        aa.wrapping_add((bb.wrapping_mul(3)) >> 3)
    } else {
        bb.wrapping_add((aa.wrapping_mul(3)) >> 3)
    }
}
