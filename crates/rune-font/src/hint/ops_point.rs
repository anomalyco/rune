use crate::hint::HintError;
use crate::hint::math::{F26Dot6, Point26, mul_16dot16, mul_div, mul14};
use crate::hint::state::Vm;
use crate::hint::zone::{CoordAxis, ZoneId};

#[derive(Clone, Copy)]
struct PointDisp {
    zone: ZoneId,
    point_ix: usize,
    dx: F26Dot6,
    dy: F26Dot6,
}

impl Vm<'_> {
    pub(crate) fn move_original(
        &mut self,
        zone: ZoneId,
        index: usize,
        distance: F26Dot6,
    ) -> Result<(), HintError> {
        let fv = self.graphics.freedom_vector;
        let fdotp = self.graphics.fdotp;
        let axis = self.graphics.freedom_axis;
        let pt = self.zone_mut(zone).original_mut(index)?;
        match axis {
            CoordAxis::X => pt.x += distance,
            CoordAxis::Y => pt.y += distance,
            CoordAxis::Both => {
                if fv.x != 0 {
                    pt.x += F26Dot6(mul_div(distance.0, fv.x, fdotp));
                }
                if fv.y != 0 {
                    pt.y += F26Dot6(mul_div(distance.0, fv.y, fdotp));
                }
            }
        }
        Ok(())
    }

    pub(crate) fn move_point(
        &mut self,
        zone: ZoneId,
        index: usize,
        distance: F26Dot6,
    ) -> Result<(), HintError> {
        let back_compat = self.graphics.backward_compatibility;
        let post_iup = back_compat && self.graphics.did_iup_x && self.graphics.did_iup_y;
        let axis = self.graphics.freedom_axis;
        let fv = self.graphics.freedom_vector;
        let fdotp = self.graphics.fdotp;
        let z = self.zone_mut(zone);
        if index >= z.cur.len() || index >= z.tags.len() {
            return Err(HintError::InvalidPointIndex(index));
        }
        match axis {
            CoordAxis::X => {
                if !back_compat {
                    z.cur[index].x += distance;
                }
                z.touch(index, CoordAxis::X)
            }
            CoordAxis::Y => {
                if !post_iup {
                    z.cur[index].y += distance;
                }
                z.touch(index, CoordAxis::Y)
            }
            CoordAxis::Both => {
                if fv.x != 0 {
                    if !back_compat {
                        z.cur[index].x += F26Dot6(mul_div(distance.0, fv.x, fdotp));
                    }
                    z.touch(index, CoordAxis::X)?;
                }
                if fv.y != 0 {
                    if !post_iup {
                        z.cur[index].y += F26Dot6(mul_div(distance.0, fv.y, fdotp));
                    }
                    z.touch(index, CoordAxis::Y)?;
                }
                Ok(())
            }
        }
    }

    fn move_zp2_point(
        &mut self,
        index: usize,
        dx: F26Dot6,
        dy: F26Dot6,
        do_touch: bool,
    ) -> Result<(), HintError> {
        let back_compat = self.graphics.backward_compatibility;
        let post_iup = back_compat && self.graphics.did_iup_x && self.graphics.did_iup_y;
        let fv = self.graphics.freedom_vector;
        let zp2 = self.graphics.zp2;
        let z = self.zone_mut(zp2);
        if index >= z.cur.len() || index >= z.tags.len() {
            return Err(HintError::InvalidPointIndex(index));
        }
        if fv.x != 0 {
            if !back_compat {
                z.cur[index].x += dx;
            }
            if do_touch {
                z.touch(index, CoordAxis::X)?;
            }
        }
        if fv.y != 0 {
            if !post_iup {
                z.cur[index].y += dy;
            }
            if do_touch {
                z.touch(index, CoordAxis::Y)?;
            }
        }
        Ok(())
    }

    fn point_displacement(&self, op: u8) -> Result<PointDisp, HintError> {
        let (zone, point_ix) = if (op & 1) != 0 {
            (self.graphics.zp0, self.graphics.rp1)
        } else {
            (self.graphics.zp1, self.graphics.rp2)
        };
        let z = self.zone(zone);
        let cur = z.point(point_ix)?;
        let orig = z.original(point_ix)?;
        let dist = self.graphics.project(cur, orig);
        let fv = self.graphics.freedom_vector;
        let fdotp = self.graphics.fdotp;
        Ok(PointDisp {
            zone,
            point_ix,
            dx: F26Dot6(mul_div(dist.0, fv.x, fdotp)),
            dy: F26Dot6(mul_div(dist.0, fv.y, fdotp)),
        })
    }

    pub(crate) fn op_gc(&mut self, op: u8) -> Result<(), HintError> {
        let p = self.pop_usize()?;
        let zp2 = self.graphics.zp2;
        if !self.graphics.pedantic && !self.in_bounds(zp2, p) {
            return self.push(0);
        }
        let val = if (op & 1) != 0 {
            self.graphics
                .dual_project(self.zone(zp2).original(p)?, Point26::ZERO)
        } else {
            self.graphics
                .project(self.zone(zp2).point(p)?, Point26::ZERO)
        };
        self.push(val.0)
    }

    #[inline(never)]
    pub(crate) fn op_scfs(&mut self) -> Result<(), HintError> {
        let value = self.pop_f26()?;
        let p = self.pop_usize()?;
        let zp2 = self.graphics.zp2;
        let proj = self
            .graphics
            .project(self.zone(zp2).point(p)?, Point26::ZERO);
        self.move_point(zp2, p, value.wrapping_sub(proj))?;
        if zp2.is_twilight() {
            let cur = self.twilight.point(p)?;
            *self.twilight.original_mut(p)? = cur;
        }
        Ok(())
    }

    #[inline(never)]
    pub(crate) fn op_md(&mut self, op: u8) -> Result<(), HintError> {
        let p1 = self.pop_usize()?;
        let p2 = self.pop_usize()?;
        let zp0 = self.graphics.zp0;
        let zp1 = self.graphics.zp1;
        if !self.graphics.pedantic && (!self.in_bounds(zp0, p2) || !self.in_bounds(zp1, p1)) {
            return self.push(0);
        }
        // Opcode 0x49 (odd) measures grid-fitted distance; 0x4A (even) measures original distance.
        let dist = if (op & 1) != 0 {
            self.graphics
                .project(self.zone(zp0).point(p2)?, self.zone(zp1).point(p1)?)
                .0
        } else if zp0.is_twilight() || zp1.is_twilight() {
            self.graphics
                .dual_project(self.zone(zp0).original(p2)?, self.zone(zp1).original(p1)?)
                .0
        } else {
            let d = self.graphics.dual_project_unscaled(
                self.zone(zp0).unscaled_point(p2),
                self.zone(zp1).unscaled_point(p1),
            );
            mul_16dot16(d, self.graphics.unscaled_to_pixels())
        };
        self.push(dist)
    }

    pub(crate) fn op_mppem(&mut self) -> Result<(), HintError> {
        self.push(self.graphics.retained.ppem)
    }

    pub(crate) fn op_mps(&mut self) -> Result<(), HintError> {
        self.push(self.graphics.retained.ppem.wrapping_mul(64))
    }

    #[inline(never)]
    pub(crate) fn op_mdap(&mut self, op: u8) -> Result<(), HintError> {
        let p = self.pop_usize()?;
        let zp0 = self.graphics.zp0;
        if !self.graphics.pedantic && !self.in_bounds(zp0, p) {
            self.graphics.rp0 = p;
            self.graphics.rp1 = p;
            return Ok(());
        }
        let dist = if (op & 1) != 0 {
            let cur = self
                .graphics
                .project(self.zone(zp0).point(p)?, Point26::ZERO);
            self.graphics.round_state.round(cur) - cur
        } else {
            F26Dot6::ZERO
        };
        self.move_point(zp0, p, dist)?;
        self.graphics.rp0 = p;
        self.graphics.rp1 = p;
        Ok(())
    }

    #[inline(never)]
    pub(crate) fn op_miap(&mut self, op: u8) -> Result<(), HintError> {
        let cvt_ix = self.pop_usize()?;
        let p = self.pop_usize()?;
        let mut dist = F26Dot6(
            *self
                .cvt
                .get(cvt_ix)
                .ok_or(HintError::InvalidCvtIndex(cvt_ix))?,
        );
        let zp0 = self.graphics.zp0;
        if zp0.is_twilight() {
            let fv = self.graphics.freedom_vector;
            let orig = Point26::new(
                F26Dot6(mul14(dist.0, fv.x)),
                F26Dot6(mul14(dist.0, fv.y)),
            );
            *self.twilight.original_mut(p)? = orig;
            *self.twilight.point_mut(p)? = orig;
        }
        let orig_dist = self
            .graphics
            .project(self.zone(zp0).point(p)?, Point26::ZERO);
        if (op & 1) != 0 {
            if dist.wrapping_sub(orig_dist).wrapping_abs()
                > self.graphics.retained.control_value_cutin
            {
                dist = orig_dist;
            }
            dist = self.graphics.round_state.round(dist);
        }
        self.move_point(zp0, p, dist.wrapping_sub(orig_dist))?;
        self.graphics.rp0 = p;
        self.graphics.rp1 = p;
        Ok(())
    }

    #[inline(never)]
    pub(crate) fn op_mdrp(&mut self, op: u8) -> Result<(), HintError> {
        let p = self.pop_usize()?;
        let zp0 = self.graphics.zp0;
        let zp1 = self.graphics.zp1;
        let rp0 = self.graphics.rp0;
        if !self.graphics.pedantic && (!self.in_bounds(zp1, p) || !self.in_bounds(zp0, rp0)) {
            self.graphics.rp1 = rp0;
            self.graphics.rp2 = p;
            if (op & 16) != 0 {
                self.graphics.rp0 = p;
            }
            return Ok(());
        }
        let mut orig_dist = if zp0.is_twilight() || zp1.is_twilight() {
            self.graphics
                .dual_project(self.zone(zp1).original(p)?, self.zone(zp0).original(rp0)?)
        } else {
            let d = self.graphics.dual_project_unscaled(
                self.zone(zp1).unscaled_point(p),
                self.zone(zp0).unscaled_point(rp0),
            );
            F26Dot6(mul_16dot16(d, self.graphics.unscaled_to_pixels()))
        };
        let cutin = self.graphics.retained.single_width_cutin;
        let sw = self.graphics.retained.single_width;
        if cutin.0 > 0
            && orig_dist.0 < sw.0.saturating_add(cutin.0)
            && orig_dist.0 > sw.0.saturating_sub(cutin.0)
        {
            orig_dist = if orig_dist >= F26Dot6::ZERO { sw } else { -sw };
        }
        let mut dist = if (op & 4) != 0 {
            self.graphics.round_state.round(orig_dist)
        } else {
            orig_dist
        };
        if (op & 8) != 0 {
            dist = clamp_min_dist(dist, orig_dist, self.graphics.retained.min_distance);
        }
        let cur_dist = self
            .graphics
            .project(self.zone(zp1).point(p)?, self.zone(zp0).point(rp0)?);
        self.move_point(zp1, p, dist.wrapping_sub(cur_dist))?;
        self.graphics.rp1 = rp0;
        self.graphics.rp2 = p;
        if (op & 16) != 0 {
            self.graphics.rp0 = p;
        }
        Ok(())
    }

    #[inline(never)]
    pub(crate) fn op_mirp(&mut self, op: u8) -> Result<(), HintError> {
        let raw_n = self.pop()?;
        let p = self.pop_usize()?;
        let n = raw_n.wrapping_add(1) as usize;
        let zp0 = self.graphics.zp0;
        let zp1 = self.graphics.zp1;
        let rp0 = self.graphics.rp0;
        if !self.graphics.pedantic
            && (!self.in_bounds(zp1, p) || !self.in_bounds(zp0, rp0) || n > self.cvt.len())
        {
            self.graphics.rp1 = rp0;
            if (op & 16) != 0 {
                self.graphics.rp0 = p;
            }
            self.graphics.rp2 = p;
            return Ok(());
        }
        let mut cvt_dist = if n == 0 {
            if self.graphics.pedantic {
                return Err(HintError::InvalidCvtIndex(raw_n as usize));
            }
            F26Dot6::ZERO
        } else {
            F26Dot6(
                *self
                    .cvt
                    .get(n - 1)
                    .ok_or(HintError::InvalidCvtIndex(n - 1))?,
            )
        };
        let cutin = self.graphics.retained.single_width_cutin;
        let sw = self.graphics.retained.single_width;
        if cvt_dist.wrapping_sub(sw).wrapping_abs() < cutin {
            cvt_dist = if cvt_dist >= F26Dot6::ZERO { sw } else { -sw };
        }
        if zp1.is_twilight() {
            // Matches FreeType/skrifa `Ins_MIRP` twilight scaling (`FT_MulFix`).
            let fv = self.graphics.freedom_vector;
            let base = self.zone(zp0).original(rp0)?;
            let pt = Point26::new(
                base.x + F26Dot6(mul_16dot16(cvt_dist.0, fv.x)),
                base.y + F26Dot6(mul_16dot16(cvt_dist.0, fv.y)),
            );
            *self.twilight.original_mut(p)? = pt;
            *self.twilight.point_mut(p)? = pt;
        }
        let orig_dist = self
            .graphics
            .dual_project(self.zone(zp1).original(p)?, self.zone(zp0).original(rp0)?);
        let cur_dist = self
            .graphics
            .project(self.zone(zp1).point(p)?, self.zone(zp0).point(rp0)?);
        if self.graphics.retained.auto_flip && (orig_dist.0 ^ cvt_dist.0) < 0 {
            cvt_dist = -cvt_dist;
        }
        let mut dist = if (op & 4) != 0 {
            if zp0 == zp1
                && cvt_dist.wrapping_sub(orig_dist).wrapping_abs()
                    > self.graphics.retained.control_value_cutin
            {
                cvt_dist = orig_dist;
            }
            self.graphics.round_state.round(cvt_dist)
        } else {
            cvt_dist
        };
        if (op & 8) != 0 {
            dist = clamp_min_dist(dist, orig_dist, self.graphics.retained.min_distance);
        }
        self.move_point(zp1, p, dist.wrapping_sub(cur_dist))?;
        self.graphics.rp1 = rp0;
        if (op & 16) != 0 {
            self.graphics.rp0 = p;
        }
        self.graphics.rp2 = p;
        Ok(())
    }

    #[inline(never)]
    pub(crate) fn op_shp(&mut self, op: u8) -> Result<(), HintError> {
        let disp = self.point_displacement(op)?;
        let count = self.graphics.loop_counter;
        self.graphics.loop_counter = 1;
        self.charge_items(count as usize)?;
        for _ in 0..count {
            let p = self.pop_usize()?;
            self.move_zp2_point(p, disp.dx, disp.dy, true)?;
        }
        Ok(())
    }

    #[inline(never)]
    pub(crate) fn op_shc(&mut self, op: u8) -> Result<(), HintError> {
        let contour_ix = self.pop_usize()?;
        let zp2 = self.graphics.zp2;
        if !self.graphics.pedantic && contour_ix >= self.zone(zp2).contours.len() {
            return Ok(());
        }
        let disp = self.point_displacement(op)?;
        let start = if contour_ix != 0 {
            self.zone(zp2).contour(contour_ix - 1)? as usize + 1
        } else {
            0
        };
        let end = if zp2.is_twilight() {
            self.zone(zp2).len()
        } else {
            self.zone(zp2).contour(contour_ix)? as usize + 1
        };
        self.charge_items(end.saturating_sub(start))?;
        for i in start..end {
            if disp.zone != zp2 || disp.point_ix != i {
                self.move_zp2_point(i, disp.dx, disp.dy, true)?;
            }
        }
        Ok(())
    }

    #[inline(never)]
    pub(crate) fn op_shz(&mut self, op: u8) -> Result<(), HintError> {
        ZoneId::from_i32(self.pop()?)?;
        let disp = self.point_displacement(op)?;
        let zp2 = self.graphics.zp2;
        let end = if zp2.is_twilight() {
            self.zone(zp2).len()
        } else if let Some(&last) = self.zone(zp2).contours.last() {
            last as usize + 1
        } else {
            0
        };
        self.charge_items(end)?;
        for i in 0..end {
            if disp.zone != zp2 || disp.point_ix != i {
                self.move_zp2_point(i, disp.dx, disp.dy, false)?;
            }
        }
        Ok(())
    }

    #[inline(never)]
    pub(crate) fn op_shpix(&mut self) -> Result<(), HintError> {
        let in_twilight = self.graphics.zp0.is_twilight()
            || self.graphics.zp1.is_twilight()
            || self.graphics.zp2.is_twilight();
        let amount = self.pop()?;
        let dx = F26Dot6(mul14(amount, self.graphics.freedom_vector.x));
        let dy = F26Dot6(mul14(amount, self.graphics.freedom_vector.y));
        let count = self.graphics.loop_counter;
        self.graphics.loop_counter = 1;
        self.charge_items(count as usize)?;
        let back_compat = self.graphics.backward_compatibility;
        let did_iup = self.graphics.did_iup_x && self.graphics.did_iup_y;
        let is_comp_y = self.graphics.is_composite && self.graphics.freedom_vector.y != 0;
        let zp2 = self.graphics.zp2;
        for _ in 0..count {
            let p = self.pop_usize()?;
            if back_compat {
                let touched_y = self.zone(zp2).is_touched(p, CoordAxis::Y)?;
                if in_twilight || (!did_iup && (is_comp_y || touched_y)) {
                    self.move_zp2_point(p, dx, dy, true)?;
                }
            } else {
                self.move_zp2_point(p, dx, dy, true)?;
            }
        }
        Ok(())
    }

    #[inline(never)]
    pub(crate) fn op_msirp(&mut self, op: u8) -> Result<(), HintError> {
        let dist = self.pop_f26()?;
        let p = self.pop_usize()?;
        let zp0 = self.graphics.zp0;
        let zp1 = self.graphics.zp1;
        let rp0 = self.graphics.rp0;
        if !self.graphics.pedantic && (!self.in_bounds(zp1, p) || !self.in_bounds(zp0, rp0)) {
            return Ok(());
        }
        if zp1.is_twilight() {
            let base = self.zone(zp0).original(rp0)?;
            *self.twilight.original_mut(p)? = base;
            self.move_original(ZoneId::Twilight, p, dist)?;
            let moved = self.twilight.original(p)?;
            *self.twilight.point_mut(p)? = moved;
        }
        let d = self
            .graphics
            .project(self.zone(zp1).point(p)?, self.zone(zp0).point(rp0)?);
        self.move_point(zp1, p, dist.wrapping_sub(d))?;
        self.graphics.rp1 = rp0;
        self.graphics.rp2 = p;
        if (op & 1) != 0 {
            self.graphics.rp0 = p;
        }
        Ok(())
    }

    #[inline(never)]
    pub(crate) fn op_alignrp(&mut self) -> Result<(), HintError> {
        let count = self.graphics.loop_counter;
        self.graphics.loop_counter = 1;
        self.charge_items(count as usize)?;
        let zp0 = self.graphics.zp0;
        let zp1 = self.graphics.zp1;
        let rp0 = self.graphics.rp0;
        for _ in 0..count {
            let p = self.pop_usize()?;
            let dist = self
                .graphics
                .project(self.zone(zp1).point(p)?, self.zone(zp0).point(rp0)?);
            self.move_point(zp1, p, -dist)?;
        }
        Ok(())
    }

}

#[inline]
fn clamp_min_dist(dist: F26Dot6, orig: F26Dot6, min_dist: F26Dot6) -> F26Dot6 {
    if orig >= F26Dot6::ZERO {
        if dist < min_dist { min_dist } else { dist }
    } else if dist > -min_dist {
        -min_dist
    } else {
        dist
    }
}
