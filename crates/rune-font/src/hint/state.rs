use crate::be::F2Dot14;
use crate::hint::math::{F26Dot6, ONE_14, Point26, PointI32, RoundState, dot14};
use crate::hint::zone::{CoordAxis, DefTable, FuncDef, ProgramKind, Zone, ZoneId};
use crate::hint::{HintError, HintMode};

/// Maximum nested `CALL` / `LOOPCALL` / `IDEF` depth.
pub const MAX_CALL_DEPTH: usize = 64;
/// Default maximum executed instructions per program invocation.
pub const MAX_INSTRUCTIONS: usize = 1_000_000;

/// Active frame on the TrueType call stack.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CallFrame {
    pub caller: ProgramKind,
    pub return_pc: usize,
    pub count: u32,
    pub def: FuncDef,
}

/// Subset of the TrueType graphics state configured by `prep` and retained across glyphs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetainedState {
    pub auto_flip: bool,
    pub control_value_cutin: F26Dot6,
    pub delta_base: u16,
    pub delta_shift: u16,
    pub instruct_control: u8,
    pub min_distance: F26Dot6,
    pub scan_control: bool,
    pub scan_type: i32,
    pub single_width_cutin: F26Dot6,
    pub single_width: F26Dot6,
    pub mode: HintMode,
    pub scale: i32,
    pub ppem: i32,
    pub is_rotated: bool,
    pub is_stretched: bool,
}

impl Default for RetainedState {
    #[inline]
    fn default() -> Self {
        Self {
            auto_flip: true,
            control_value_cutin: F26Dot6(68), // 17/16 px
            delta_base: 9,
            delta_shift: 3,
            instruct_control: 0,
            min_distance: F26Dot6::ONE,
            scan_control: false,
            scan_type: 0,
            single_width_cutin: F26Dot6::ZERO,
            single_width: F26Dot6::ZERO,
            mode: HintMode::Vertical,
            scale: 0,
            ppem: 0,
            is_rotated: false,
            is_stretched: false,
        }
    }
}

impl RetainedState {
    /// Creates a default retained state bound to `mode`, `scale`, and rounded `ppem`.
    #[inline]
    pub fn new(mode: HintMode, scale: i32, ppem: i32) -> Self {
        Self {
            mode,
            scale,
            ppem,
            ..Self::default()
        }
    }
}

/// Complete TrueType graphics state (persistent fields plus per-glyph state and v40 flags).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GraphicsState {
    pub retained: RetainedState,
    pub proj_vector: PointI32,
    pub proj_axis: CoordAxis,
    pub dual_proj_vector: PointI32,
    pub dual_proj_axis: CoordAxis,
    pub freedom_vector: PointI32,
    pub freedom_axis: CoordAxis,
    pub fdotp: i32,
    pub round_state: RoundState,
    pub rp0: usize,
    pub rp1: usize,
    pub rp2: usize,
    pub loop_counter: u32,
    pub zp0: ZoneId,
    pub zp1: ZoneId,
    pub zp2: ZoneId,
    pub is_composite: bool,
    pub backward_compatibility: bool,
    pub pedantic: bool,
    pub did_iup_x: bool,
    pub did_iup_y: bool,
}

impl Default for GraphicsState {
    #[inline]
    fn default() -> Self {
        Self {
            retained: RetainedState::default(),
            proj_vector: PointI32::UNIT_X,
            proj_axis: CoordAxis::X,
            dual_proj_vector: PointI32::UNIT_X,
            dual_proj_axis: CoordAxis::X,
            freedom_vector: PointI32::UNIT_X,
            freedom_axis: CoordAxis::X,
            fdotp: ONE_14,
            round_state: RoundState::default(),
            rp0: 0,
            rp1: 0,
            rp2: 0,
            loop_counter: 1,
            zp0: ZoneId::Glyph,
            zp1: ZoneId::Glyph,
            zp2: ZoneId::Glyph,
            is_composite: false,
            backward_compatibility: true,
            pedantic: true,
            did_iup_x: false,
            did_iup_y: false,
        }
    }
}

impl GraphicsState {
    /// Resets per-program graphics state fields while keeping `retained`, `is_composite`, and
    /// `pedantic`.
    pub fn reset(&mut self) {
        let retained = self.retained;
        let is_composite = self.is_composite;
        let pedantic = self.pedantic;
        *self = Self {
            retained,
            is_composite,
            pedantic,
            ..Self::default()
        };
        self.update_projection_state();
    }

    /// Resets retained `prep` fields to specification defaults while keeping `mode`, `scale`, and
    /// `ppem`.
    pub fn reset_retained(&mut self) {
        let r = self.retained;
        self.retained = RetainedState {
            mode: r.mode,
            scale: r.scale,
            ppem: r.ppem,
            is_rotated: r.is_rotated,
            is_stretched: r.is_stretched,
            ..RetainedState::default()
        };
    }

    /// Scale multiplier mapping `unscaled` coordinates to `F26Dot6` pixels (`1.0` for composites).
    #[inline]
    pub const fn unscaled_to_pixels(&self) -> i32 {
        if self.is_composite {
            1 << 16
        } else {
            self.retained.scale
        }
    }

    /// Recomputes cached axis tags and `fdotp` after modifying projection or freedom vectors.
    pub fn update_projection_state(&mut self) {
        let pv = self.proj_vector;
        let dv = self.dual_proj_vector;
        let fv = self.freedom_vector;
        self.fdotp = if fv.x == ONE_14 {
            pv.x
        } else if fv.y == ONE_14 {
            pv.y
        } else {
            (((pv.x as i64 * fv.x as i64).wrapping_add(pv.y as i64 * fv.y as i64)) >> 14) as i32
        };
        self.proj_axis = axis_of(pv);
        self.dual_proj_axis = axis_of(dv);
        self.freedom_axis = if self.fdotp == ONE_14 {
            axis_of(fv)
        } else {
            CoordAxis::Both
        };
        if self.fdotp.wrapping_abs() < 0x400 {
            self.fdotp = ONE_14;
        }
    }

    /// Projects `v1 - v2` onto the current projection vector.
    #[inline]
    pub const fn project(&self, v1: Point26, v2: Point26) -> F26Dot6 {
        match self.proj_axis {
            CoordAxis::X => v1.x.wrapping_sub(v2.x),
            CoordAxis::Y => v1.y.wrapping_sub(v2.y),
            CoordAxis::Both => F26Dot6(dot14(
                v1.x.0.wrapping_sub(v2.x.0),
                v1.y.0.wrapping_sub(v2.y.0),
                self.proj_vector.x,
                self.proj_vector.y,
            )),
        }
    }

    /// Projects `v1 - v2` onto the dual projection vector.
    #[inline]
    pub const fn dual_project(&self, v1: Point26, v2: Point26) -> F26Dot6 {
        match self.dual_proj_axis {
            CoordAxis::X => v1.x.wrapping_sub(v2.x),
            CoordAxis::Y => v1.y.wrapping_sub(v2.y),
            CoordAxis::Both => F26Dot6(dot14(
                v1.x.0.wrapping_sub(v2.x.0),
                v1.y.0.wrapping_sub(v2.y.0),
                self.dual_proj_vector.x,
                self.dual_proj_vector.y,
            )),
        }
    }

    /// Projects an unscaled difference `v1 - v2` onto the dual projection vector.
    #[inline]
    pub const fn dual_project_unscaled(&self, v1: PointI32, v2: PointI32) -> i32 {
        match self.dual_proj_axis {
            CoordAxis::X => v1.x.wrapping_sub(v2.x),
            CoordAxis::Y => v1.y.wrapping_sub(v2.y),
            CoordAxis::Both => dot14(
                v1.x.wrapping_sub(v2.x),
                v1.y.wrapping_sub(v2.y),
                self.dual_proj_vector.x,
                self.dual_proj_vector.y,
            ),
        }
    }
}

#[inline]
const fn axis_of(v: PointI32) -> CoordAxis {
    if v.x == ONE_14 {
        CoordAxis::X
    } else if v.y == ONE_14 {
        CoordAxis::Y
    } else {
        CoordAxis::Both
    }
}

/// TrueType bytecode virtual machine operating over caller-supplied buffers.
#[derive(Debug)]
pub struct Vm<'a> {
    pub graphics: GraphicsState,
    pub(crate) stack: &'a mut [i32],
    pub(crate) sp: usize,
    pub(crate) cvt: &'a mut [i32],
    pub(crate) storage: &'a mut [i32],
    pub twilight: &'a mut Zone,
    pub glyph: &'a mut Zone,
    pub(crate) fdefs: DefTable<'a>,
    pub(crate) idefs: DefTable<'a>,
    pub(crate) coords: &'a [F2Dot14],
    pub(crate) axis_count: u16,
    pub max_instructions: usize,
    pub(crate) executed: usize,
    pub(crate) backward_jumps: usize,
    pub(crate) loop_calls: usize,
    pub(crate) loop_limit: usize,
    pub(crate) call_stack: [CallFrame; MAX_CALL_DEPTH],
    pub(crate) call_depth: usize,
    pub(crate) initial_program: ProgramKind,
    pub(crate) current_program: ProgramKind,
    pub(crate) pc: usize,
}

impl<'a> Vm<'a> {
    /// Creates a new VM with pedantic bounds checking enabled by default.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        retained: RetainedState,
        stack: &'a mut [i32],
        cvt: &'a mut [i32],
        storage: &'a mut [i32],
        twilight: &'a mut Zone,
        glyph: &'a mut Zone,
        fdefs: DefTable<'a>,
        idefs: DefTable<'a>,
        coords: &'a [F2Dot14],
        axis_count: u16,
    ) -> Self {
        let loop_limit = compute_loop_limit(cvt.len(), glyph.len());
        let graphics = GraphicsState {
            retained,
            pedantic: true,
            ..GraphicsState::default()
        };
        Self {
            graphics,
            stack,
            sp: 0,
            cvt,
            storage,
            twilight,
            glyph,
            fdefs,
            idefs,
            coords,
            axis_count,
            max_instructions: MAX_INSTRUCTIONS,
            executed: 0,
            backward_jumps: 0,
            loop_calls: 0,
            loop_limit,
            call_stack: [CallFrame::default(); MAX_CALL_DEPTH],
            call_depth: 0,
            initial_program: ProgramKind::Glyph,
            current_program: ProgramKind::Glyph,
            pc: 0,
        }
    }

    /// Returns the active contents of the value stack.
    #[inline]
    pub fn stack_values(&self) -> &[i32] {
        &self.stack[..self.sp]
    }

    /// Returns a shared slice of the Control Value Table.
    #[inline]
    pub fn cvt(&self) -> &[i32] {
        self.cvt
    }

    /// Returns a shared slice of the storage area.
    #[inline]
    pub fn storage(&self) -> &[i32] {
        self.storage
    }

    #[inline]
    pub fn zone(&self, id: ZoneId) -> &Zone {
        match id {
            ZoneId::Twilight => self.twilight,
            ZoneId::Glyph => self.glyph,
        }
    }

    #[inline]
    pub fn zone_mut(&mut self, id: ZoneId) -> &mut Zone {
        match id {
            ZoneId::Twilight => self.twilight,
            ZoneId::Glyph => self.glyph,
        }
    }

    #[inline]
    pub(crate) fn in_bounds(&self, id: ZoneId, index: usize) -> bool {
        index < self.zone(id).cur.len()
    }

    #[inline]
    pub(crate) fn push(&mut self, value: i32) -> Result<(), HintError> {
        let slot = self.stack.get_mut(self.sp).ok_or(HintError::StackOverflow)?;
        *slot = value;
        self.sp += 1;
        Ok(())
    }

    #[inline]
    pub(crate) fn pop(&mut self) -> Result<i32, HintError> {
        if self.sp > 0 {
            self.sp -= 1;
            Ok(self.stack[self.sp])
        } else if self.graphics.pedantic {
            Err(HintError::StackUnderflow)
        } else {
            Ok(0)
        }
    }

    #[inline]
    pub(crate) fn pop_f26(&mut self) -> Result<F26Dot6, HintError> {
        Ok(F26Dot6(self.pop()?))
    }

    #[inline]
    pub(crate) fn pop_usize(&mut self) -> Result<usize, HintError> {
        Ok(self.pop()? as usize)
    }

    #[inline]
    pub(crate) fn unary(
        &mut self,
        f: impl FnOnce(i32) -> Result<i32, HintError>,
    ) -> Result<(), HintError> {
        let a = self.pop()?;
        self.push(f(a)?)
    }

    #[inline]
    pub(crate) fn binary(
        &mut self,
        f: impl FnOnce(i32, i32) -> Result<i32, HintError>,
    ) -> Result<(), HintError> {
        let b = self.pop()?;
        let a = self.pop()?;
        self.push(f(a, b)?)
    }

    #[inline]
    pub(crate) fn charge_instruction(&mut self) -> Result<(), HintError> {
        self.executed = self.executed.saturating_add(1);
        if self.executed > self.max_instructions {
            return Err(HintError::InstructionBudgetExceeded);
        }
        Ok(())
    }

    #[inline]
    pub(crate) fn charge_items(&mut self, items: usize) -> Result<(), HintError> {
        self.executed = self.executed.saturating_add(items.saturating_sub(1));
        if self.executed > self.max_instructions {
            return Err(HintError::InstructionBudgetExceeded);
        }
        Ok(())
    }

    #[inline(never)]
    pub(crate) fn reset_program(&mut self, kind: ProgramKind, is_composite: bool) {
        self.initial_program = kind;
        self.current_program = kind;
        self.sp = 0;
        self.pc = 0;
        self.call_depth = 0;
        self.executed = 0;
        self.backward_jumps = 0;
        self.loop_calls = 0;
        let pt_count = match kind {
            ProgramKind::Glyph => self.glyph.len(),
            ProgramKind::Font | ProgramKind::Prep => 0,
        };
        self.loop_limit = compute_loop_limit(self.cvt.len(), pt_count);
        self.graphics.is_composite = is_composite;
        self.graphics.reset();
        match kind {
            ProgramKind::Font => {
                if let DefTable::Mut(defs) = &mut self.fdefs {
                    defs.fill(FuncDef::default());
                }
                if let DefTable::Mut(defs) = &mut self.idefs {
                    defs.fill(FuncDef::default());
                }
            }
            ProgramKind::Prep => {
                self.graphics.backward_compatibility = false;
            }
            ProgramKind::Glyph => {
                if (self.graphics.retained.instruct_control & 0x02) != 0 {
                    self.graphics.reset_retained();
                }
                self.graphics.backward_compatibility = self
                    .graphics
                    .retained
                    .mode
                    .backward_compatibility(self.graphics.retained.instruct_control);
            }
        }
    }
}

/// FreeType-compatible loop/backward-jump budget for a program invocation.
#[inline]
pub(crate) fn compute_loop_limit(cvt_len: usize, point_count: usize) -> usize {
    if point_count > 0 {
        point_count.saturating_mul(10).max(50) + (cvt_len / 10).max(50)
    } else {
        300usize.saturating_add(cvt_len.saturating_mul(22))
    }
}
