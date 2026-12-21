use core::mem::swap;

use crate::hint::HintError;
use crate::hint::math::{F26Dot6, Point26, div_16dot16, mul_16dot16, mul_div};
use crate::hint::state::Vm;
use crate::hint::zone::{CoordAxis, Zone};

impl Zone {
    /// Interpolates untouched outline points along `axis` (`IUP[X]` / `IUP[Y]`).
    #[inline(never)]
    pub fn iup(&mut self, axis: CoordAxis) -> Result<(), HintError> {
        let total = self.cur.len();
        if total == 0 {
            return Ok(());
        }
        let mut point = 0usize;
        for ci in 0..self.contours.len() {
            let mut end_point = self.contour(ci)? as usize;
            if end_point >= total {
                end_point = total - 1;
            }
            let first_point = point;
            if first_point > end_point {
                continue;
            }
            while point <= end_point && !self.is_touched(point, axis)? {
                point += 1;
            }
            if point <= end_point {
                let first_touched = point;
                let mut cur_touched = point;
                point += 1;
                while point <= end_point {
                    if self.is_touched(point, axis)? {
                        self.iup_interpolate(axis, cur_touched + 1, point - 1, cur_touched, point)?;
                        cur_touched = point;
                    }
                    point += 1;
                }
                if cur_touched == first_touched {
                    self.iup_shift(axis, first_point, end_point, cur_touched)?;
                } else {
                    self.iup_interpolate(
                        axis,
                        cur_touched + 1,
                        end_point,
                        cur_touched,
                        first_touched,
                    )?;
                    if first_touched > first_point {
                        self.iup_interpolate(
                            axis,
                            first_point,
                            first_touched - 1,
                            cur_touched,
                            first_touched,
                        )?;
                    }
                }
            }
        }
        Ok(())
    }

    #[inline(never)]
    fn iup_shift(
        &mut self,
        axis: CoordAxis,
        p1: usize,
        p2: usize,
        p: usize,
    ) -> Result<(), HintError> {
        if p1 > p2 || p < p1 || p > p2 {
            return Ok(());
        }
        if axis == CoordAxis::X {
            let delta = self.point(p)?.x - self.original(p)?.x;
            if delta != F26Dot6::ZERO {
                for i in p1..=p2 {
                    if i != p {
                        self.cur[i].x += delta;
                    }
                }
            }
        } else {
            let delta = self.point(p)?.y - self.original(p)?.y;
            if delta != F26Dot6::ZERO {
                for i in p1..=p2 {
                    if i != p {
                        self.cur[i].y += delta;
                    }
                }
            }
        }
        Ok(())
    }

    #[inline(never)]
    fn iup_interpolate(
        &mut self,
        axis: CoordAxis,
        p1: usize,
        p2: usize,
        mut ref1: usize,
        mut ref2: usize,
    ) -> Result<(), HintError> {
        if p1 > p2 {
            return Ok(());
        }
        let max_pts = self.cur.len().min(self.orig.len()).min(self.unscaled.len());
        if ref1 >= max_pts || ref2 >= max_pts || p2 >= max_pts {
            return Ok(());
        }
        let is_x = axis == CoordAxis::X;
        let mut orus1 = if is_x {
            self.unscaled[ref1].x
        } else {
            self.unscaled[ref1].y
        };
        let mut orus2 = if is_x {
            self.unscaled[ref2].x
        } else {
            self.unscaled[ref2].y
        };
        if orus1 > orus2 {
            swap(&mut orus1, &mut orus2);
            swap(&mut ref1, &mut ref2);
        }
        let (org1, org2, cur1, cur2) = if is_x {
            (
                self.orig[ref1].x,
                self.orig[ref2].x,
                self.cur[ref1].x,
                self.cur[ref2].x,
            )
        } else {
            (
                self.orig[ref1].y,
                self.orig[ref2].y,
                self.cur[ref1].y,
                self.cur[ref2].y,
            )
        };
        let delta1 = cur1 - org1;
        let delta2 = cur2 - org2;
        if cur1 == cur2 || orus1 == orus2 {
            for i in p1..=p2 {
                let a = if is_x { self.orig[i].x } else { self.orig[i].y };
                let out = if a <= org1 {
                    a + delta1
                } else if a >= org2 {
                    a + delta2
                } else {
                    cur1
                };
                if is_x {
                    self.cur[i].x = out;
                } else {
                    self.cur[i].y = out;
                }
            }
        } else {
            let scale = div_16dot16((cur2 - cur1).0, orus2.wrapping_sub(orus1));
            for i in p1..=p2 {
                let (a, u) = if is_x {
                    (self.orig[i].x, self.unscaled[i].x)
                } else {
                    (self.orig[i].y, self.unscaled[i].y)
                };
                let out = if a <= org1 {
                    a + delta1
                } else if a >= org2 {
                    a + delta2
                } else {
                    cur1 + F26Dot6(mul_16dot16(u.wrapping_sub(orus1), scale))
                };
                if is_x {
                    self.cur[i].x = out;
                } else {
                    self.cur[i].y = out;
                }
            }
        }
        Ok(())
    }
}

impl Vm<'_> {
    #[inline(never)]
    pub(crate) fn op_iup(&mut self, op: u8) -> Result<(), HintError> {
        let axis = if (op & 1) != 0 {
            CoordAxis::X
        } else {
            CoordAxis::Y
        };
        // FreeType/skrifa v40 backward-compatibility: allow IUP until both axes have run.
        if self.graphics.backward_compatibility {
            if self.graphics.did_iup_x && self.graphics.did_iup_y {
                return Ok(());
            }
            if axis == CoordAxis::X {
                self.graphics.did_iup_x = true;
            } else {
                self.graphics.did_iup_y = true;
            }
        }
        self.charge_items(self.glyph.len())?;
        self.glyph.iup(axis)
    }

    #[inline(never)]
    pub(crate) fn op_deltap(&mut self, base_offset: u32) -> Result<(), HintError> {
        let raw_n = self.pop()?;
        if raw_n < 0 && self.graphics.pedantic {
            return Err(HintError::InvalidStackValue(raw_n));
        }
        let n = if self.graphics.pedantic {
            let want = raw_n as usize;
            if want.saturating_mul(2) > self.sp {
                return Err(HintError::StackUnderflow);
            }
            want
        } else {
            (raw_n.max(0) as usize).min(self.sp / 2)
        };
        self.charge_items(n)?;
        let ppem = self.graphics.retained.ppem as u32;
        let bias = base_offset.wrapping_add(self.graphics.retained.delta_base as u32);
        let shift = 6i32.saturating_sub(self.graphics.retained.delta_shift as i32) as u32;
        let zp0 = self.graphics.zp0;
        let back_compat = self.graphics.backward_compatibility;
        let did_iup = self.graphics.did_iup_x && self.graphics.did_iup_y;
        let is_comp_y = self.graphics.is_composite && self.graphics.freedom_vector.y != 0;
        let pedantic = self.graphics.pedantic;
        for _ in 0..n {
            let p = self.pop_usize()?;
            let b = self.pop()?;
            if !self.in_bounds(zp0, p) {
                if pedantic {
                    return Err(HintError::InvalidPointIndex(p));
                }
                continue;
            }
            let c = ((b as u32 & 0xF0) >> 4).wrapping_add(bias);
            if ppem == c {
                let mut step = (b & 0x0F) - 8;
                if step >= 0 {
                    step += 1;
                }
                let dist = F26Dot6(step.wrapping_shl(shift));
                if back_compat {
                    let touched_y = self.zone(zp0).is_touched(p, CoordAxis::Y)?;
                    if !did_iup && (is_comp_y || touched_y) {
                        self.move_point(zp0, p, dist)?;
                    }
                } else {
                    self.move_point(zp0, p, dist)?;
                }
            }
        }
        Ok(())
    }

    #[inline(never)]
    pub(crate) fn op_deltac(&mut self, base_offset: u32) -> Result<(), HintError> {
        let raw_n = self.pop()?;
        if raw_n < 0 && self.graphics.pedantic {
            return Err(HintError::InvalidStackValue(raw_n));
        }
        let n = if self.graphics.pedantic {
            let want = raw_n as usize;
            if want.saturating_mul(2) > self.sp {
                return Err(HintError::StackUnderflow);
            }
            want
        } else {
            (raw_n.max(0) as usize).min(self.sp / 2)
        };
        self.charge_items(n)?;
        let ppem = self.graphics.retained.ppem as u32;
        let bias = base_offset.wrapping_add(self.graphics.retained.delta_base as u32);
        let shift = 6i32.saturating_sub(self.graphics.retained.delta_shift as i32) as u32;
        let pedantic = self.graphics.pedantic;
        for _ in 0..n {
            let cvt_ix = self.pop_usize()?;
            let b = self.pop()?;
            let c = ((b as u32 & 0xF0) >> 4).wrapping_add(bias);
            if ppem == c {
                let mut step = (b & 0x0F) - 8;
                if step >= 0 {
                    step += 1;
                }
                let dist = step.wrapping_shl(shift);
                if let Some(slot) = self.cvt.get_mut(cvt_ix) {
                    *slot = slot.wrapping_add(dist);
                } else if pedantic {
                    return Err(HintError::InvalidCvtIndex(cvt_ix));
                }
            }
        }
        Ok(())
    }
}

impl Vm<'_> {
    #[inline(never)]
    pub(crate) fn op_isect(&mut self) -> Result<(), HintError> {
        let b1 = self.pop_usize()?;
        let b0 = self.pop_usize()?;
        let a1 = self.pop_usize()?;
        let a0 = self.pop_usize()?;
        let p = self.pop_usize()?;
        let pa0 = self.zone(self.graphics.zp1).point(a0)?;
        let pa1 = self.zone(self.graphics.zp1).point(a1)?;
        let pb0 = self.zone(self.graphics.zp0).point(b0)?;
        let pb1 = self.zone(self.graphics.zp0).point(b1)?;
        let dbx = pb1.x.0.wrapping_sub(pb0.x.0);
        let dby = pb1.y.0.wrapping_sub(pb0.y.0);
        let dax = pa1.x.0.wrapping_sub(pa0.x.0);
        let day = pa1.y.0.wrapping_sub(pa0.y.0);
        let dx = pb0.x.0.wrapping_sub(pa0.x.0);
        let dy = pb0.y.0.wrapping_sub(pa0.y.0);
        let disc = mul_div(dax, dby.wrapping_neg(), 64).wrapping_add(mul_div(day, dbx, 64));
        let dot = mul_div(dax, dbx, 64).wrapping_add(mul_div(day, dby, 64));
        let (nx, ny) = if disc != 0
            && (disc.unsigned_abs() as u64) * 19 > (dot.unsigned_abs() as u64)
        {
            let v = mul_div(dx, dby.wrapping_neg(), 64).wrapping_add(mul_div(dy, dbx, 64));
            (
                pa0.x.0.wrapping_add(mul_div(v, dax, disc)),
                pa0.y.0.wrapping_add(mul_div(v, day, disc)),
            )
        } else {
            let sx = pa0.x.0 as i64 + pa1.x.0 as i64 + pb0.x.0 as i64 + pb1.x.0 as i64;
            let sy = pa0.y.0 as i64 + pa1.y.0 as i64 + pb0.y.0 as i64 + pb1.y.0 as i64;
            ((sx / 4) as i32, (sy / 4) as i32)
        };
        let zp2 = self.graphics.zp2;
        *self.zone_mut(zp2).point_mut(p)? = Point26::new(F26Dot6(nx), F26Dot6(ny));
        self.zone_mut(zp2).touch(p, CoordAxis::Both)
    }

    #[inline(never)]
    pub(crate) fn op_alignpts(&mut self) -> Result<(), HintError> {
        let p2 = self.pop_usize()?;
        let p1 = self.pop_usize()?;
        let zp0 = self.graphics.zp0;
        let zp1 = self.graphics.zp1;
        let dist = F26Dot6(
            self.graphics
                .project(self.zone(zp0).point(p2)?, self.zone(zp1).point(p1)?)
                .0
                / 2,
        );
        self.move_point(zp1, p1, dist)?;
        self.move_point(zp0, p2, -dist)
    }

    #[inline(never)]
    pub(crate) fn op_ip(&mut self) -> Result<(), HintError> {
        let count = self.graphics.loop_counter;
        self.graphics.loop_counter = 1;
        self.charge_items(count as usize)?;
        let zp0 = self.graphics.zp0;
        let zp1 = self.graphics.zp1;
        let zp2 = self.graphics.zp2;
        let rp1 = self.graphics.rp1;
        let rp2 = self.graphics.rp2;
        if !self.graphics.pedantic && (!self.in_bounds(zp0, rp1) || !self.in_bounds(zp1, rp2)) {
            return Ok(());
        }
        let in_twilight = zp0.is_twilight() || zp1.is_twilight() || zp2.is_twilight();
        let orus_base = if in_twilight {
            self.zone(zp0).original(rp1)?
        } else {
            let u = self.zone(zp0).unscaled_point(rp1);
            Point26::new(F26Dot6(u.x), F26Dot6(u.y))
        };
        let cur_base = self.zone(zp0).point(rp1)?;
        let old_range = if in_twilight {
            self.graphics
                .dual_project(self.zone(zp1).original(rp2)?, orus_base)
        } else {
            let u = self.zone(zp1).unscaled_point(rp2);
            self.graphics
                .dual_project(Point26::new(F26Dot6(u.x), F26Dot6(u.y)), orus_base)
        };
        let cur_range = self.graphics.project(self.zone(zp1).point(rp2)?, cur_base);
        for _ in 0..count {
            let p = self.pop_usize()?;
            if !self.graphics.pedantic && !self.in_bounds(zp2, p) {
                continue;
            }
            let orig_dist = if in_twilight {
                self.graphics
                    .dual_project(self.zone(zp2).original(p)?, orus_base)
            } else {
                let u = self.zone(zp2).unscaled_point(p);
                self.graphics
                    .dual_project(Point26::new(F26Dot6(u.x), F26Dot6(u.y)), orus_base)
            };
            let cur_dist = self.graphics.project(self.zone(zp2).point(p)?, cur_base);
            let new_dist = if orig_dist == F26Dot6::ZERO {
                F26Dot6::ZERO
            } else if old_range != F26Dot6::ZERO {
                F26Dot6(mul_div(orig_dist.0, cur_range.0, old_range.0))
            } else {
                orig_dist
            };
            self.move_point(zp2, p, new_dist.wrapping_sub(cur_dist))?;
        }
        Ok(())
    }

    #[inline(never)]
    pub(crate) fn op_utp(&mut self) -> Result<(), HintError> {
        let p = self.pop_usize()?;
        let fv = self.graphics.freedom_vector;
        let axis = match (fv.x != 0, fv.y != 0) {
            (true, true) => Some(CoordAxis::Both),
            (true, false) => Some(CoordAxis::X),
            (false, true) => Some(CoordAxis::Y),
            (false, false) => None,
        };
        if let Some(axis) = axis {
            let zp0 = self.graphics.zp0;
            self.zone_mut(zp0).untouch(p, axis)?;
        }
        Ok(())
    }
}
