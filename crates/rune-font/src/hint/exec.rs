use crate::hint::HintError;
use crate::hint::state::{CallFrame, MAX_CALL_DEPTH, Vm};
use crate::hint::zone::{FuncDef, ProgramKind};

impl Vm<'_> {
    /// Resets per-program state and executes `kind` against the supplied `fpgm`, `prep`, and
    /// `glyph` bytecode slices.
    pub fn run(
        &mut self,
        kind: ProgramKind,
        fpgm: &[u8],
        prep: &[u8],
        glyph: &[u8],
        is_composite: bool,
    ) -> Result<(), HintError> {
        self.reset_program(kind, is_composite);
        let programs = [fpgm, prep, glyph];
        loop {
            let code = programs[self.current_program as usize];
            if self.pc >= code.len() {
                if self.call_depth > 0 {
                    return Err(HintError::UnexpectedEof);
                }
                break;
            }
            self.charge_instruction()?;
            let op_pc = self.pc;
            let op = code[op_pc];
            self.pc = op_pc + 1;
            self.dispatch(op, op_pc, &programs)?;
        }
        Ok(())
    }

    fn dispatch(&mut self, op: u8, op_pc: usize, programs: &[&[u8]; 3]) -> Result<(), HintError> {
        match op {
            0x00..=0x05 => self.op_svtca(op),
            0x06..=0x09 => self.op_svtl(op),
            0x0A => self.op_spvfs(),
            0x0B => self.op_sfvfs(),
            0x0C => self.op_gpv(),
            0x0D => self.op_gfv(),
            0x0E => self.op_sfvtpv(),
            0x0F => self.op_isect(),
            0x10 => self.op_srp0(),
            0x11 => self.op_srp1(),
            0x12 => self.op_srp2(),
            0x13 => self.op_szp0(),
            0x14 => self.op_szp1(),
            0x15 => self.op_szp2(),
            0x16 => self.op_szps(),
            0x17 => self.op_sloop(),
            0x18 => self.op_rtg(),
            0x19 => self.op_rthg(),
            0x1A => self.op_smd(),
            0x1B => self.op_else(programs),
            0x1C => self.do_jump(true, op_pc, programs),
            0x1D => self.op_scvtci(),
            0x1E => self.op_sswci(),
            0x1F => self.op_ssw(),
            0x20 => self.op_dup(),
            0x21 => {
                self.pop()?;
                Ok(())
            }
            0x22 => {
                self.sp = 0;
                Ok(())
            }
            0x23 => self.op_swap(),
            0x24 => self.push(self.sp as i32),
            0x25 => self.op_cindex(),
            0x26 => self.op_mindex(),
            0x27 => self.op_alignpts(),
            0x29 => self.op_utp(),
            0x2A => self.op_loopcall(programs),
            0x2B => self.op_call(programs),
            0x2C => self.op_def(false, programs),
            0x2D => self.op_endf(),
            0x2E..=0x2F => self.op_mdap(op),
            0x30..=0x31 => self.op_iup(op),
            0x32..=0x33 => self.op_shp(op),
            0x34..=0x35 => self.op_shc(op),
            0x36..=0x37 => self.op_shz(op),
            0x38 => self.op_shpix(),
            0x39 => self.op_ip(),
            0x3A..=0x3B => self.op_msirp(op),
            0x3C => self.op_alignrp(),
            0x3D => self.op_rtdg(),
            0x3E..=0x3F => self.op_miap(op),
            0x40 => self.op_npushb(programs),
            0x41 => self.op_npushw(programs),
            0x42 => self.op_ws(),
            0x43 => self.op_rs(),
            0x44 => self.op_wcvtp(),
            0x45 => self.op_rcvt(),
            0x46..=0x47 => self.op_gc(op),
            0x48 => self.op_scfs(),
            0x49..=0x4A => self.op_md(op),
            0x4B => self.op_mppem(),
            0x4C => self.op_mps(),
            0x4D => {
                self.graphics.retained.auto_flip = true;
                Ok(())
            }
            0x4E => {
                self.graphics.retained.auto_flip = false;
                Ok(())
            }
            0x4F => {
                self.pop()?;
                Ok(())
            }
            0x50 => self.op_lt(),
            0x51 => self.op_lteq(),
            0x52 => self.op_gt(),
            0x53 => self.op_gteq(),
            0x54 => self.op_eq(),
            0x55 => self.op_neq(),
            0x56 => self.op_odd(),
            0x57 => self.op_even(),
            0x58 => self.op_if(programs),
            0x59 => Ok(()),
            0x5A => self.op_and(),
            0x5B => self.op_or(),
            0x5C => self.op_not(),
            0x5D => self.op_deltap(0),
            0x5E => self.op_sdb(),
            0x5F => self.op_sds(),
            0x60 => self.op_add(),
            0x61 => self.op_sub(),
            0x62 => self.op_div(),
            0x63 => self.op_mul(),
            0x64 => self.op_abs(),
            0x65 => self.op_neg(),
            0x66 => self.op_floor(),
            0x67 => self.op_ceiling(),
            0x68..=0x6B => self.op_round(),
            0x6C..=0x6F => Ok(()),
            0x70 => self.op_wcvtf(),
            0x71 => self.op_deltap(16),
            0x72 => self.op_deltap(32),
            0x73 => self.op_deltac(0),
            0x74 => self.op_deltac(16),
            0x75 => self.op_deltac(32),
            0x76 => self.op_sround(false),
            0x77 => self.op_sround(true),
            0x78 => {
                let cond = self.pop()?;
                self.do_jump(cond != 0, op_pc, programs)
            }
            0x79 => {
                let cond = self.pop()?;
                self.do_jump(cond == 0, op_pc, programs)
            }
            0x7A => self.op_roff(),
            0x7C => self.op_rutg(),
            0x7D => self.op_rdtg(),
            0x7E => self.op_sangw(),
            0x7F => Ok(()),
            0x80 => self.op_flippt(),
            0x81 => self.op_fliprg(true),
            0x82 => self.op_fliprg(false),
            0x85 => self.op_scanctrl(),
            0x86..=0x87 => self.op_sdpvtl(op),
            0x88 => self.op_getinfo(),
            0x89 => self.op_def(true, programs),
            0x8A => self.op_roll(),
            0x8B => self.op_max(),
            0x8C => self.op_min(),
            0x8D => self.op_scantype(),
            0x8E => self.op_instctrl(),
            0x91 => self.op_getvariation(programs),
            0x92 => self.op_getdata(programs),
            0xB0..=0xB7 => self.push_inline_bytes((op - 0xB0) as usize + 1, programs),
            0xB8..=0xBF => self.push_inline_words((op - 0xB8) as usize + 1, programs),
            0xC0..=0xDF => self.op_mdrp(op),
            0xE0..=0xFF => self.op_mirp(op),
            _ => self.do_call(true, 1, op as i32, programs),
        }
    }

    fn op_npushb(&mut self, programs: &[&[u8]; 3]) -> Result<(), HintError> {
        let code = programs[self.current_program as usize];
        let count = *code.get(self.pc).ok_or(HintError::UnexpectedEof)? as usize;
        self.pc += 1;
        self.push_inline_bytes(count, programs)
    }

    fn op_npushw(&mut self, programs: &[&[u8]; 3]) -> Result<(), HintError> {
        let code = programs[self.current_program as usize];
        let count = *code.get(self.pc).ok_or(HintError::UnexpectedEof)? as usize;
        self.pc += 1;
        self.push_inline_words(count, programs)
    }

    fn push_inline_bytes(&mut self, count: usize, programs: &[&[u8]; 3]) -> Result<(), HintError> {
        let code = programs[self.current_program as usize];
        let end = self.pc.checked_add(count).ok_or(HintError::UnexpectedEof)?;
        let bytes = code.get(self.pc..end).ok_or(HintError::UnexpectedEof)?;
        let sp_end = self.sp.checked_add(count).ok_or(HintError::StackOverflow)?;
        let dst = self
            .stack
            .get_mut(self.sp..sp_end)
            .ok_or(HintError::StackOverflow)?;
        for (out, &b) in dst.iter_mut().zip(bytes.iter()) {
            *out = b as i32;
        }
        self.sp = sp_end;
        self.pc = end;
        Ok(())
    }

    fn push_inline_words(&mut self, count: usize, programs: &[&[u8]; 3]) -> Result<(), HintError> {
        let code = programs[self.current_program as usize];
        let byte_len = count.checked_mul(2).ok_or(HintError::UnexpectedEof)?;
        let end = self
            .pc
            .checked_add(byte_len)
            .ok_or(HintError::UnexpectedEof)?;
        let bytes = code.get(self.pc..end).ok_or(HintError::UnexpectedEof)?;
        let sp_end = self.sp.checked_add(count).ok_or(HintError::StackOverflow)?;
        let dst = self
            .stack
            .get_mut(self.sp..sp_end)
            .ok_or(HintError::StackOverflow)?;
        for (out, chunk) in dst.iter_mut().zip(bytes.chunks_exact(2)) {
            *out = i16::from_be_bytes([chunk[0], chunk[1]]) as i32;
        }
        self.sp = sp_end;
        self.pc = end;
        Ok(())
    }

    fn op_dup(&mut self) -> Result<(), HintError> {
        let v = if self.sp > 0 {
            self.stack[self.sp - 1]
        } else if self.graphics.pedantic {
            return Err(HintError::StackUnderflow);
        } else {
            0
        };
        self.push(v)
    }

    fn op_swap(&mut self) -> Result<(), HintError> {
        let a = self.pop()?;
        let b = self.pop()?;
        self.push(a)?;
        self.push(b)
    }

    fn op_cindex(&mut self) -> Result<(), HintError> {
        if self.sp == 0 {
            return Err(HintError::StackUnderflow);
        }
        let top_ix = self.sp - 1;
        let raw = self.stack[top_ix];
        if raw <= 0 || raw as usize > top_ix {
            return Err(HintError::StackUnderflow);
        }
        let src = top_ix - raw as usize;
        self.stack[top_ix] = self.stack[src];
        Ok(())
    }

    fn op_mindex(&mut self) -> Result<(), HintError> {
        if self.sp < 2 {
            return Err(HintError::StackUnderflow);
        }
        let top_ix = self.sp - 1;
        let raw = self.stack[top_ix];
        if raw <= 0 || raw as usize > top_ix {
            return Err(HintError::StackUnderflow);
        }
        let count = raw as usize;
        self.charge_items(count)?;
        let src = top_ix - count;
        let value = self.stack[src];
        self.stack.copy_within(src + 1..top_ix, src);
        self.stack[top_ix - 1] = value;
        self.sp -= 1;
        Ok(())
    }

    fn op_roll(&mut self) -> Result<(), HintError> {
        let a = self.pop()?;
        let b = self.pop()?;
        let c = self.pop()?;
        self.push(b)?;
        self.push(a)?;
        self.push(c)
    }

    fn op_if(&mut self, programs: &[&[u8]; 3]) -> Result<(), HintError> {
        if self.pop()? != 0 {
            return Ok(());
        }
        let mut depth = 1usize;
        while depth > 0 {
            let (_, op) = self.skip_next_op(programs)?;
            match op {
                0x58 => depth += 1,
                0x1B if depth == 1 => break,
                0x59 => depth -= 1,
                _ => {}
            }
        }
        Ok(())
    }

    fn op_else(&mut self, programs: &[&[u8]; 3]) -> Result<(), HintError> {
        let mut depth = 1usize;
        while depth > 0 {
            let (_, op) = self.skip_next_op(programs)?;
            match op {
                0x58 => depth += 1,
                0x59 => depth -= 1,
                _ => {}
            }
        }
        Ok(())
    }

    fn do_jump(&mut self, take: bool, op_pc: usize, programs: &[&[u8]; 3]) -> Result<(), HintError> {
        let offset = self.pop()?;
        if !take {
            return Ok(());
        }
        let code = programs[self.current_program as usize];
        let target = (op_pc as i64) + (offset as i64);
        if target < 0 || target as usize > code.len() {
            return Err(HintError::InvalidJump);
        }
        if offset <= 0 {
            self.backward_jumps += 1;
            if self.backward_jumps > self.loop_limit {
                return Err(HintError::InstructionBudgetExceeded);
            }
        }
        self.pc = target as usize;
        Ok(())
    }

    #[inline(never)]
    fn op_def(&mut self, is_idef: bool, programs: &[&[u8]; 3]) -> Result<(), HintError> {
        let key = self.pop()?;
        if self.initial_program == ProgramKind::Glyph {
            return Err(HintError::DefinitionInGlyphProgram);
        }
        let (slot, steps) = if is_idef {
            self.idefs.allocate_index_counted(key)
        } else {
            self.fdefs.allocate_index_counted(key)
        };
        self.charge_items(steps)?;
        let slot = slot?;
        let start = self.pc;
        let end_pc = loop {
            let (op_pc, op) = self.skip_next_op(programs)?;
            match op {
                0x2C | 0x89 => return Err(HintError::NestedDefinition),
                0x2D => break op_pc,
                _ => {}
            }
        };
        let def = FuncDef {
            start: start as u32,
            end: (end_pc + 1) as u32,
            key,
            program: self.current_program,
            active: true,
        };
        if is_idef {
            self.idefs.set(slot, def)
        } else {
            self.fdefs.set(slot, def)
        }
    }

    fn op_call(&mut self, programs: &[&[u8]; 3]) -> Result<(), HintError> {
        let key = self.pop()?;
        self.do_call(false, 1, key, programs)
    }

    fn op_loopcall(&mut self, programs: &[&[u8]; 3]) -> Result<(), HintError> {
        let key = self.pop()?;
        let count = self.pop()?;
        if count <= 0 {
            return Ok(());
        }
        self.loop_calls = self.loop_calls.saturating_add(count as usize);
        if self.loop_calls > self.loop_limit {
            return Err(HintError::InstructionBudgetExceeded);
        }
        self.do_call(false, count as u32, key, programs)
    }

    pub(crate) fn do_call(
        &mut self,
        is_idef: bool,
        count: u32,
        key: i32,
        programs: &[&[u8]; 3],
    ) -> Result<(), HintError> {
        let (def, steps) = if is_idef {
            let (res, steps) = self.idefs.get_counted(key);
            (res.map_err(|_| HintError::UnhandledOpcode(key as u8)), steps)
        } else {
            self.fdefs.get_counted(key)
        };
        self.charge_items(steps)?;
        let def = def?;
        let target_code = programs[def.program as usize];
        if (def.start as usize) > target_code.len() {
            return Err(HintError::UnexpectedEof);
        }
        if self.call_depth >= MAX_CALL_DEPTH {
            return Err(HintError::CallStackOverflow);
        }
        self.call_stack[self.call_depth] = CallFrame {
            caller: self.current_program,
            return_pc: self.pc,
            count,
            def,
        };
        self.call_depth += 1;
        self.current_program = def.program;
        self.pc = def.start as usize;
        Ok(())
    }

    fn op_endf(&mut self) -> Result<(), HintError> {
        if self.call_depth == 0 {
            return Err(HintError::CallStackUnderflow);
        }
        let frame = &mut self.call_stack[self.call_depth - 1];
        if frame.count > 1 {
            frame.count -= 1;
            self.pc = frame.def.start as usize;
        } else {
            let caller = frame.caller;
            let ret = frame.return_pc;
            self.call_depth -= 1;
            self.current_program = caller;
            self.pc = ret;
        }
        Ok(())
    }

    #[inline(never)]
    fn skip_next_op(&mut self, programs: &[&[u8]; 3]) -> Result<(usize, u8), HintError> {
        self.charge_instruction()?;
        let code = programs[self.current_program as usize];
        let op_pc = self.pc;
        let op = *code.get(op_pc).ok_or(HintError::UnexpectedEof)?;
        let mut next = op_pc + 1;
        match op {
            0x40 => {
                let n = *code.get(next).ok_or(HintError::UnexpectedEof)? as usize;
                next = next
                    .checked_add(1)
                    .and_then(|v| v.checked_add(n))
                    .ok_or(HintError::UnexpectedEof)?;
            }
            0x41 => {
                let n = *code.get(next).ok_or(HintError::UnexpectedEof)? as usize;
                next = n
                    .checked_mul(2)
                    .and_then(|b| b.checked_add(1))
                    .and_then(|b| next.checked_add(b))
                    .ok_or(HintError::UnexpectedEof)?;
            }
            0xB0..=0xB7 => {
                next = next
                    .checked_add((op - 0xB0) as usize + 1)
                    .ok_or(HintError::UnexpectedEof)?;
            }
            0xB8..=0xBF => {
                next = next
                    .checked_add(((op - 0xB8) as usize + 1) * 2)
                    .ok_or(HintError::UnexpectedEof)?;
            }
            _ => {}
        }
        if next > code.len() {
            return Err(HintError::UnexpectedEof);
        }
        self.pc = next;
        Ok((op_pc, op))
    }
}
