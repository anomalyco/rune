use crate::hint::HintError;
use crate::hint::math::{
    F26Dot6, ONE_14, Point26, PointI32, RoundMode, ceil_26, floor_26, mul_16dot16, mul_div,
    mul_div_no_round, normalize14,
};
use crate::hint::state::Vm;
use crate::hint::zone::ZoneId;

impl Vm<'_> {
    pub(crate) fn op_lt(&mut self) -> Result<(), HintError> {
        self.binary(|a, b| Ok(i32::from(a < b)))
    }

    pub(crate) fn op_lteq(&mut self) -> Result<(), HintError> {
        self.binary(|a, b| Ok(i32::from(a <= b)))
    }

    pub(crate) fn op_gt(&mut self) -> Result<(), HintError> {
        self.binary(|a, b| Ok(i32::from(a > b)))
    }

    pub(crate) fn op_gteq(&mut self) -> Result<(), HintError> {
        self.binary(|a, b| Ok(i32::from(a >= b)))
    }

    pub(crate) fn op_eq(&mut self) -> Result<(), HintError> {
        self.binary(|a, b| Ok(i32::from(a == b)))
    }

    pub(crate) fn op_neq(&mut self) -> Result<(), HintError> {
        self.binary(|a, b| Ok(i32::from(a != b)))
    }

    pub(crate) fn op_odd(&mut self) -> Result<(), HintError> {
        let rs = self.graphics.round_state;
        self.unary(|e| Ok(i32::from((rs.round(F26Dot6(e)).0 & 127) == 64)))
    }

    pub(crate) fn op_even(&mut self) -> Result<(), HintError> {
        let rs = self.graphics.round_state;
        self.unary(|e| Ok(i32::from((rs.round(F26Dot6(e)).0 & 127) == 0)))
    }

    pub(crate) fn op_and(&mut self) -> Result<(), HintError> {
        self.binary(|a, b| Ok(i32::from(a != 0 && b != 0)))
    }

    pub(crate) fn op_or(&mut self) -> Result<(), HintError> {
        self.binary(|a, b| Ok(i32::from(a != 0 || b != 0)))
    }

    pub(crate) fn op_not(&mut self) -> Result<(), HintError> {
        self.unary(|e| Ok(i32::from(e == 0)))
    }

    pub(crate) fn op_add(&mut self) -> Result<(), HintError> {
        self.binary(|a, b| Ok(a.wrapping_add(b)))
    }

    pub(crate) fn op_sub(&mut self) -> Result<(), HintError> {
        self.binary(|a, b| Ok(a.wrapping_sub(b)))
    }

    pub(crate) fn op_div(&mut self) -> Result<(), HintError> {
        self.binary(|a, b| {
            if b == 0 {
                Err(HintError::DivideByZero)
            } else {
                Ok(mul_div_no_round(a, 64, b))
            }
        })
    }

    pub(crate) fn op_mul(&mut self) -> Result<(), HintError> {
        self.binary(|a, b| Ok(mul_div(a, b, 64)))
    }

    pub(crate) fn op_abs(&mut self) -> Result<(), HintError> {
        self.unary(|n| Ok(n.wrapping_abs()))
    }

    pub(crate) fn op_neg(&mut self) -> Result<(), HintError> {
        self.unary(|n| Ok(n.wrapping_neg()))
    }

    pub(crate) fn op_floor(&mut self) -> Result<(), HintError> {
        self.unary(|n| Ok(floor_26(n)))
    }

    pub(crate) fn op_ceiling(&mut self) -> Result<(), HintError> {
        self.unary(|n| Ok(ceil_26(n)))
    }

    pub(crate) fn op_max(&mut self) -> Result<(), HintError> {
        self.binary(|a, b| Ok(a.max(b)))
    }

    pub(crate) fn op_min(&mut self) -> Result<(), HintError> {
        self.binary(|a, b| Ok(a.min(b)))
    }

    pub(crate) fn op_round(&mut self) -> Result<(), HintError> {
        let rs = self.graphics.round_state;
        self.unary(|n| Ok(rs.round(F26Dot6(n)).0))
    }

    pub(crate) fn op_rtg(&mut self) -> Result<(), HintError> {
        self.graphics.round_state.mode = RoundMode::Grid;
        Ok(())
    }

    pub(crate) fn op_rthg(&mut self) -> Result<(), HintError> {
        self.graphics.round_state.mode = RoundMode::HalfGrid;
        Ok(())
    }

    pub(crate) fn op_rtdg(&mut self) -> Result<(), HintError> {
        self.graphics.round_state.mode = RoundMode::DoubleGrid;
        Ok(())
    }

    pub(crate) fn op_rdtg(&mut self) -> Result<(), HintError> {
        self.graphics.round_state.mode = RoundMode::DownToGrid;
        Ok(())
    }

    pub(crate) fn op_rutg(&mut self) -> Result<(), HintError> {
        self.graphics.round_state.mode = RoundMode::UpToGrid;
        Ok(())
    }

    pub(crate) fn op_roff(&mut self) -> Result<(), HintError> {
        self.graphics.round_state.mode = RoundMode::Off;
        Ok(())
    }

    pub(crate) fn op_sround(&mut self, is_45: bool) -> Result<(), HintError> {
        let selector = self.pop()?;
        self.graphics.round_state.set_super(selector, is_45);
        Ok(())
    }

    pub(crate) fn op_svtca(&mut self, op: u8) -> Result<(), HintError> {
        let x = ((op as i32) & 1) << 14;
        let y = x ^ ONE_14;
        let v = PointI32::new(x, y);
        if op < 4 {
            self.graphics.proj_vector = v;
            self.graphics.dual_proj_vector = v;
        }
        if (op & 2) == 0 {
            self.graphics.freedom_vector = v;
        }
        self.graphics.update_projection_state();
        Ok(())
    }

    pub(crate) fn op_svtl(&mut self, op: u8) -> Result<(), HintError> {
        let index1 = self.pop_usize()?;
        let index2 = self.pop_usize()?;
        let parallel = (op & 1) == 0;
        let p1 = self.zone(self.graphics.zp1).point(index2)?;
        let p2 = self.zone(self.graphics.zp2).point(index1)?;
        let v = line_vector(p1, p2, parallel);
        if op < 8 {
            self.graphics.proj_vector = v;
            self.graphics.dual_proj_vector = v;
        } else {
            self.graphics.freedom_vector = v;
        }
        self.graphics.update_projection_state();
        Ok(())
    }

    pub(crate) fn op_sdpvtl(&mut self, op: u8) -> Result<(), HintError> {
        let index1 = self.pop_usize()?;
        let index2 = self.pop_usize()?;
        let parallel = (op & 1) == 0;
        let o1 = self.zone(self.graphics.zp1).original(index2)?;
        let o2 = self.zone(self.graphics.zp2).original(index1)?;
        let c1 = self.zone(self.graphics.zp1).point(index2)?;
        let c2 = self.zone(self.graphics.zp2).point(index1)?;
        self.graphics.dual_proj_vector = line_vector(o1, o2, parallel);
        self.graphics.proj_vector = line_vector(c1, c2, parallel);
        self.graphics.update_projection_state();
        Ok(())
    }

    pub(crate) fn op_spvfs(&mut self) -> Result<(), HintError> {
        let y = self.pop()? as i16 as i32;
        let x = self.pop()? as i16 as i32;
        let v = if x == 0 && y == 0 {
            self.graphics.proj_vector
        } else {
            normalize14(x, y)
        };
        self.graphics.proj_vector = v;
        self.graphics.dual_proj_vector = v;
        self.graphics.update_projection_state();
        Ok(())
    }

    pub(crate) fn op_sfvfs(&mut self) -> Result<(), HintError> {
        let y = self.pop()? as i16 as i32;
        let x = self.pop()? as i16 as i32;
        let v = if x == 0 && y == 0 {
            self.graphics.freedom_vector
        } else {
            normalize14(x, y)
        };
        self.graphics.freedom_vector = v;
        self.graphics.update_projection_state();
        Ok(())
    }

    pub(crate) fn op_gpv(&mut self) -> Result<(), HintError> {
        let v = self.graphics.proj_vector;
        self.push(v.x)?;
        self.push(v.y)
    }

    pub(crate) fn op_gfv(&mut self) -> Result<(), HintError> {
        let v = self.graphics.freedom_vector;
        self.push(v.x)?;
        self.push(v.y)
    }

    pub(crate) fn op_sfvtpv(&mut self) -> Result<(), HintError> {
        self.graphics.freedom_vector = self.graphics.proj_vector;
        self.graphics.update_projection_state();
        Ok(())
    }

    pub(crate) fn op_srp0(&mut self) -> Result<(), HintError> {
        self.graphics.rp0 = self.pop_usize()?;
        Ok(())
    }

    pub(crate) fn op_srp1(&mut self) -> Result<(), HintError> {
        self.graphics.rp1 = self.pop_usize()?;
        Ok(())
    }

    pub(crate) fn op_srp2(&mut self) -> Result<(), HintError> {
        self.graphics.rp2 = self.pop_usize()?;
        Ok(())
    }

    pub(crate) fn op_szp0(&mut self) -> Result<(), HintError> {
        self.graphics.zp0 = ZoneId::from_i32(self.pop()?)?;
        Ok(())
    }

    pub(crate) fn op_szp1(&mut self) -> Result<(), HintError> {
        self.graphics.zp1 = ZoneId::from_i32(self.pop()?)?;
        Ok(())
    }

    pub(crate) fn op_szp2(&mut self) -> Result<(), HintError> {
        self.graphics.zp2 = ZoneId::from_i32(self.pop()?)?;
        Ok(())
    }

    pub(crate) fn op_szps(&mut self) -> Result<(), HintError> {
        let zp = ZoneId::from_i32(self.pop()?)?;
        self.graphics.zp0 = zp;
        self.graphics.zp1 = zp;
        self.graphics.zp2 = zp;
        Ok(())
    }

    pub(crate) fn op_sloop(&mut self) -> Result<(), HintError> {
        let n = self.pop()?;
        if n < 0 {
            return Err(HintError::NegativeLoopCounter);
        }
        self.graphics.loop_counter = (n as u32).min(0xFFFF);
        Ok(())
    }

    pub(crate) fn op_smd(&mut self) -> Result<(), HintError> {
        self.graphics.retained.min_distance = self.pop_f26()?;
        Ok(())
    }

    pub(crate) fn op_scvtci(&mut self) -> Result<(), HintError> {
        self.graphics.retained.control_value_cutin = self.pop_f26()?;
        Ok(())
    }

    pub(crate) fn op_sswci(&mut self) -> Result<(), HintError> {
        self.graphics.retained.single_width_cutin = self.pop_f26()?;
        Ok(())
    }

    pub(crate) fn op_ssw(&mut self) -> Result<(), HintError> {
        let n = self.pop()?;
        self.graphics.retained.single_width = F26Dot6(mul_16dot16(n, self.graphics.retained.scale));
        Ok(())
    }

    pub(crate) fn op_sangw(&mut self) -> Result<(), HintError> {
        self.pop()?;
        Ok(())
    }

    pub(crate) fn op_sdb(&mut self) -> Result<(), HintError> {
        self.graphics.retained.delta_base = self.pop()? as u16;
        Ok(())
    }

    pub(crate) fn op_sds(&mut self) -> Result<(), HintError> {
        let n = self.pop()?;
        if n as u32 > 6 {
            return Err(HintError::InvalidStackValue(n));
        }
        self.graphics.retained.delta_shift = n as u16;
        Ok(())
    }

    pub(crate) fn op_flippt(&mut self) -> Result<(), HintError> {
        let count = self.graphics.loop_counter as usize;
        self.graphics.loop_counter = 1;
        self.charge_items(count)?;
        if self.graphics.backward_compatibility
            && self.graphics.did_iup_x
            && self.graphics.did_iup_y
        {
            for _ in 0..count {
                self.pop()?;
            }
            return Ok(());
        }
        for _ in 0..count {
            let p = self.pop_usize()?;
            self.glyph.flip_on_curve(p)?;
        }
        Ok(())
    }

    pub(crate) fn op_fliprg(&mut self, on: bool) -> Result<(), HintError> {
        let raw_high = self.pop()?;
        let raw_low = self.pop()?;
        if self.graphics.backward_compatibility
            && self.graphics.did_iup_x
            && self.graphics.did_iup_y
        {
            return Ok(());
        }
        if raw_low < 0 || raw_high < 0 || raw_low > raw_high {
            return Err(HintError::InvalidPointIndex(raw_low as usize));
        }
        let low = raw_low as usize;
        let end = (raw_high as usize)
            .checked_add(1)
            .ok_or(HintError::InvalidPointIndex(raw_high as usize))?;
        if end > self.glyph.tags.len() {
            return Err(HintError::InvalidPointIndex(low));
        }
        self.charge_items(end - low)?;
        self.glyph.set_on_curve(low, end, on)
    }
}

fn line_vector(p1: Point26, p2: Point26, parallel: bool) -> PointI32 {
    let mut a = p1.x.0.wrapping_sub(p2.x.0);
    let mut b = p1.y.0.wrapping_sub(p2.y.0);
    if a == 0 && b == 0 {
        a = ONE_14;
    } else if !parallel {
        let prev_b = b;
        b = a;
        a = prev_b.wrapping_neg();
    }
    normalize14(a, b)
}
