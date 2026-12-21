use alloc::vec::Vec;

use crate::be::{F2Dot14, round_f32, round_f32_to_i32, try_reserve, vec_bytes};
use crate::cff::CachedCff;
use crate::cff::index::{CachedCff2, Index};
use crate::error::FontError;
use crate::hvar::ItemVariationStore;
use crate::outline::OutlineSink;

/// Maximum nested subroutine call depth per the Type 2 / CFF2 CharString specification.
pub const MAX_SUBR_DEPTH: usize = 10;
/// Maximum operator count executed per CharString to guard against denial-of-service inputs.
pub const MAX_CHARSTRING_OPS: usize = 65_536;

const CFF1_MAX_STACK: usize = 48;
const CFF2_MAX_STACK: usize = 513;

/// Reusable scratch storage for CFF/CFF2 CharString execution (zero allocations after warmup).
#[derive(Debug, Default)]
pub(crate) struct CffScratch {
    pub stack: Vec<f32>,
    pub scalars: Vec<f32>,
    pub(crate) cache: Vec<CachedCff>,
    pub(crate) cff2_cache: Vec<CachedCff2>,
    pub(crate) active_font: Option<(u64, u32)>,
}

impl Clone for CffScratch {
    fn clone(&self) -> Self {
        Self {
            stack: self.stack.clone(),
            scalars: self.scalars.clone(),
            cache: self.cache.clone(),
            cff2_cache: self.cff2_cache.clone(),
            // Never inherit an active `with_font_id` scope into a clone that may outlive it.
            active_font: None,
        }
    }
}

impl CffScratch {
    #[inline]
    pub const fn new() -> Self {
        Self {
            stack: Vec::new(),
            scalars: Vec::new(),
            cache: Vec::new(),
            cff2_cache: Vec::new(),
            active_font: None,
        }
    }

    #[inline]
    pub(crate) fn allocated_bytes(&self) -> usize {
        let Self { stack, scalars, cache, cff2_cache, active_font: _ } = self;
        let cache_bytes = cache
            .iter()
            .fold(vec_bytes(cache), |acc, entry| acc.saturating_add(entry.allocated_bytes()));
        let cff2_bytes = cff2_cache
            .iter()
            .fold(vec_bytes(cff2_cache), |acc, e| acc.saturating_add(e.allocated_bytes()));
        vec_bytes(stack)
            .saturating_add(vec_bytes(scalars))
            .saturating_add(cache_bytes)
            .saturating_add(cff2_bytes)
    }
}

/// Returns `true` if a CFF2 `Private` DICT uses `blend` (op `23`) or an invalid/truncated token.
pub(super) fn private_dict_has_blend(data: &[u8]) -> bool {
    let mut i = 0usize;
    while let Some(&b) = data.get(i) {
        let step = match b {
            23 | 31 | 255 => return true,
            0..=11 | 13..=22 | 24..=27 | 32..=246 => 1,
            12 | 247..=254 => 2,
            28 => 3,
            29 => 5,
            30 => {
                let Some(rel) = data.get(i + 1..).and_then(|s| {
                    s.iter().position(|&bcd| (bcd >> 4) == 0xF || (bcd & 0x0F) == 0xF)
                }) else { return true };
                rel + 2
            }
        };
        i = i.saturating_add(step);
        if i > data.len() { return true; }
    }
    false
}

/// Deferred CFF v1 deprecated `endchar` 4-operand `seac` composite component request.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Seac {
    pub adx: f32,
    pub ady: f32,
    pub bchar: u8,
    pub achar: u8,
    pub depth: usize,
}

/// Execution context for a single CFF v1 or CFF2 CharString.
pub(crate) struct CharStringCtx<'a> {
    pub is_cff2: bool,
    pub global_subrs: Index<'a>,
    pub local_subrs: Index<'a>,
    pub vstore: Option<ItemVariationStore<'a>>,
    pub coords: &'a [F2Dot14],
    pub vsindex: u16,
}

struct Pen<'a, S: OutlineSink + ?Sized> {
    sink: &'a mut S,
    x: f32,
    y: f32,
    open: bool,
}

impl<'a, S: OutlineSink + ?Sized> Pen<'a, S> {
    fn new(sink: &'a mut S) -> Self {
        Self { sink, x: 0.0, y: 0.0, open: false }
    }

    #[inline]
    fn close_if_open(&mut self) {
        if self.open {
            self.sink.close();
            self.open = false;
        }
    }

    #[inline]
    fn rmove(&mut self, dx: f32, dy: f32) {
        self.close_if_open();
        self.x += dx;
        self.y += dy;
        self.sink.move_to(self.x, self.y);
        self.open = true;
    }

    #[inline]
    fn rline(&mut self, dx: f32, dy: f32) {
        self.x += dx;
        self.y += dy;
        self.sink.line_to(self.x, self.y);
    }

    #[inline]
    fn rcurve(&mut self, dx1: f32, dy1: f32, dx2: f32, dy2: f32, dx3: f32, dy3: f32) {
        let c1x = self.x + dx1;
        let c1y = self.y + dy1;
        let c2x = c1x + dx2;
        let c2y = c1y + dy2;
        let x = c2x + dx3;
        let y = c2y + dy3;
        self.x = x;
        self.y = y;
        self.sink.curve_to(c1x, c1y, c2x, c2y, x, y);
    }
}

#[cfg(test)]
#[inline]
fn evaluate<S: OutlineSink + ?Sized>(
    program: &[u8],
    ctx: &CharStringCtx<'_>,
    initial_depth: usize,
    ops: &mut usize,
    in_seac: bool,
    scratch: &mut CffScratch,
    sink: &mut S,
) -> Result<Option<Seac>, FontError> {
    // Wrap in a `Sized` forwarder so `?Sized` callers (such as `&mut dyn OutlineSink`) coerce
    // cleanly into the single non-generic `evaluate_dyn` monomorphization.
    let mut erased = crate::outline::DynSink(sink);
    evaluate_dyn(program, ctx, initial_depth, ops, in_seac, scratch, &mut erased)
}

/// Evaluates a Type 2 or CFF2 CharString byte stream, emitting contours directly into `sink`.
#[inline(never)]
pub(crate) fn evaluate_dyn(
    program: &[u8],
    ctx: &CharStringCtx<'_>,
    initial_depth: usize,
    ops: &mut usize,
    in_seac: bool,
    scratch: &mut CffScratch,
    sink: &mut dyn OutlineSink,
) -> Result<Option<Seac>, FontError> {
    if initial_depth > MAX_SUBR_DEPTH {
        return Err(FontError::SubroutineDepthExceeded);
    }
    let max_stack = if ctx.is_cff2 { CFF2_MAX_STACK } else { CFF1_MAX_STACK };
    scratch.stack.clear();
    scratch.scalars.clear();

    let mut region_count = 0usize;
    let mut scalars_loaded = false;
    let mut vsindex = ctx.vsindex;
    let mut has_width = ctx.is_cff2;
    let mut num_stems = 0usize;
    let mut pen = Pen::new(sink);

    let mut frames: [(&[u8], usize); MAX_SUBR_DEPTH + 1] = [(&[], 0); MAX_SUBR_DEPTH + 1];
    frames[0] = (program, 0);
    let mut depth = 0usize;

    loop {
        let (code, pos) = frames[depth];
        if pos >= code.len() {
            if depth == 0 {
                pen.close_if_open();
                return Ok(None);
            }
            depth -= 1;
            continue;
        }
        let b0 = code[pos];
        frames[depth].1 = pos + 1;

        if let Some(num) = read_number(b0, code, &mut frames[depth].1)? {
            if scratch.stack.len() >= max_stack {
                return Err(FontError::InvalidCharString);
            }
            try_reserve(&mut scratch.stack, 1)?;
            scratch.stack.push(num);
            continue;
        }

        *ops = ops.saturating_add(1);
        if *ops > MAX_CHARSTRING_OPS {
            return Err(FontError::CharStringLimitExceeded);
        }

        match b0 {
            // hstem, vstem, hstemhm, vstemhm
            1 | 3 | 18 | 23 => {
                consume_stem_args(&mut scratch.stack, &mut has_width, &mut num_stems);
            }
            // hintmask, cntrmask
            19 | 20 => {
                consume_stem_args(&mut scratch.stack, &mut has_width, &mut num_stems);
                let mask_bytes = num_stems.div_ceil(8);
                let next = frames[depth]
                    .1
                    .checked_add(mask_bytes)
                    .ok_or(FontError::Overflow)?;
                if next > frames[depth].0.len() {
                    return Err(FontError::UnexpectedEof);
                }
                frames[depth].1 = next;
            }
            // vmoveto
            4 => {
                let args = strip_width(&scratch.stack, &mut has_width, 1);
                if args.is_empty() {
                    return Err(FontError::InvalidCharString);
                }
                let dy = args[0];
                scratch.stack.clear();
                pen.rmove(0.0, dy);
            }
            // hmoveto
            22 => {
                let args = strip_width(&scratch.stack, &mut has_width, 1);
                if args.is_empty() {
                    return Err(FontError::InvalidCharString);
                }
                let dx = args[0];
                scratch.stack.clear();
                pen.rmove(dx, 0.0);
            }
            // rmoveto
            21 => {
                let args = strip_width(&scratch.stack, &mut has_width, 2);
                if args.len() < 2 {
                    return Err(FontError::InvalidCharString);
                }
                let (dx, dy) = (args[0], args[1]);
                scratch.stack.clear();
                pen.rmove(dx, dy);
            }
            // rlineto
            5 => {
                let args = &scratch.stack;
                if args.len() < 2 || args.len() % 2 != 0 {
                    return Err(FontError::InvalidCharString);
                }
                for pair in args.chunks_exact(2) {
                    pen.rline(pair[0], pair[1]);
                }
                scratch.stack.clear();
            }
            // hlineto / vlineto
            6 | 7 => {
                let args = &scratch.stack;
                if args.is_empty() {
                    return Err(FontError::InvalidCharString);
                }
                let mut horiz = b0 == 6;
                for &v in args {
                    if horiz {
                        pen.rline(v, 0.0);
                    } else {
                        pen.rline(0.0, v);
                    }
                    horiz = !horiz;
                }
                scratch.stack.clear();
            }
            // rrcurveto
            8 => {
                emit_rrcurve(&scratch.stack, &mut pen)?;
                scratch.stack.clear();
            }
            // rcurveline
            24 => {
                let n = scratch.stack.len();
                if n < 8 || (n - 2) % 6 != 0 {
                    return Err(FontError::InvalidCharString);
                }
                emit_rrcurve(&scratch.stack[..n - 2], &mut pen)?;
                pen.rline(scratch.stack[n - 2], scratch.stack[n - 1]);
                scratch.stack.clear();
            }
            // rlinecurve
            25 => {
                let n = scratch.stack.len();
                if n < 8 || (n - 6) % 2 != 0 {
                    return Err(FontError::InvalidCharString);
                }
                for pair in scratch.stack[..n - 6].chunks_exact(2) {
                    pen.rline(pair[0], pair[1]);
                }
                emit_rrcurve(&scratch.stack[n - 6..], &mut pen)?;
                scratch.stack.clear();
            }
            // vvcurveto
            26 => {
                emit_vv_or_hh(&scratch.stack, false, &mut pen)?;
                scratch.stack.clear();
            }
            // hhcurveto
            27 => {
                emit_vv_or_hh(&scratch.stack, true, &mut pen)?;
                scratch.stack.clear();
            }
            // vhcurveto / hvcurveto
            30 | 31 => {
                emit_alt_curves(&scratch.stack, b0 == 31, &mut pen)?;
                scratch.stack.clear();
            }
            // callsubr / callgsubr
            10 | 29 => {
                let raw = scratch.stack.pop().ok_or(FontError::InvalidCharString)?;
                if !raw.is_finite() {
                    return Err(FontError::InvalidCharString);
                }
                if initial_depth + depth >= MAX_SUBR_DEPTH {
                    return Err(FontError::SubroutineDepthExceeded);
                }
                let index = if b0 == 10 { ctx.local_subrs } else { ctx.global_subrs };
                let biased = round_f32_to_i32(raw)
                    .checked_add(index.subr_bias())
                    .ok_or(FontError::InvalidCharString)?;
                let subr_id = u32::try_from(biased).map_err(|_| FontError::InvalidCharString)?;
                let subr = index.get(subr_id).ok_or(FontError::InvalidCharString)?;
                depth += 1;
                frames[depth] = (subr, 0);
            }
            // return
            11 => {
                if depth == 0 {
                    pen.close_if_open();
                    return Ok(None);
                }
                depth -= 1;
            }
            // endchar (CFF v1 only, including deprecated 4-operand seac composite)
            14 => {
                if ctx.is_cff2 {
                    return Err(FontError::InvalidCharString);
                }
                let seac = if scratch.stack.len() == 4 || (!has_width && scratch.stack.len() == 5) {
                    if in_seac {
                        return Err(FontError::InvalidCharString);
                    }
                    let achar = seac_code(scratch.stack.pop().ok_or(FontError::InvalidCharString)?)?;
                    let bchar = seac_code(scratch.stack.pop().ok_or(FontError::InvalidCharString)?)?;
                    let ady = scratch.stack.pop().ok_or(FontError::InvalidCharString)?;
                    let adx = scratch.stack.pop().ok_or(FontError::InvalidCharString)?;
                    Some(Seac { adx, ady, bchar, achar, depth: initial_depth + depth })
                } else {
                    None
                };
                scratch.stack.clear();
                pen.close_if_open();
                return Ok(seac);
            }
            // vsindex (CFF2 only)
            15 if ctx.is_cff2 => {
                let raw = scratch.stack.pop().ok_or(FontError::InvalidCharString)?;
                vsindex = u16::try_from(round_f32_to_i32(raw))
                    .map_err(|_| FontError::InvalidCharString)?;
                scalars_loaded = false;
                scratch.stack.clear();
            }
            // blend (CFF2 only)
            16 if ctx.is_cff2 => {
                if !scalars_loaded {
                    region_count = load_region_scalars(ctx, vsindex, &mut scratch.scalars)?;
                    scalars_loaded = true;
                }
                apply_blend(&mut scratch.stack, &scratch.scalars, region_count, max_stack)?;
            }
            // Two-byte escape operator
            12 => {
                let p = frames[depth].1;
                let b1 = *frames[depth].0.get(p).ok_or(FontError::UnexpectedEof)?;
                frames[depth].1 = p + 1;
                match b1 {
                    34 => emit_hflex(&scratch.stack, &mut pen)?,
                    35 => emit_flex(&scratch.stack, &mut pen)?,
                    36 => emit_hflex1(&scratch.stack, &mut pen)?,
                    37 => emit_flex1(&scratch.stack, &mut pen)?,
                    _ => return Err(FontError::UnsupportedFormat),
                }
                scratch.stack.clear();
            }
            _ => return Err(FontError::UnsupportedFormat),
        }
    }
}

#[inline]
fn seac_code(v: f32) -> Result<u8, FontError> {
    if !v.is_finite() || v < 0.0 || v > 255.0 || round_f32(v) != v {
        return Err(FontError::InvalidCharString);
    }
    Ok(v as u8)
}

fn read_number(b0: u8, code: &[u8], pos: &mut usize) -> Result<Option<f32>, FontError> {
    match b0 {
        32..=246 => Ok(Some((b0 as i32 - 139) as f32)),
        247..=250 => {
            let b1 = *code.get(*pos).ok_or(FontError::UnexpectedEof)? as i32;
            *pos += 1;
            Ok(Some(((b0 as i32 - 247) * 256 + b1 + 108) as f32))
        }
        251..=254 => {
            let b1 = *code.get(*pos).ok_or(FontError::UnexpectedEof)? as i32;
            *pos += 1;
            Ok(Some((-(b0 as i32 - 251) * 256 - b1 - 108) as f32))
        }
        28 => {
            let bytes = code.get(*pos..*pos + 2).ok_or(FontError::UnexpectedEof)?;
            *pos += 2;
            Ok(Some(i16::from_be_bytes([bytes[0], bytes[1]]) as f32))
        }
        255 => {
            let bytes = code.get(*pos..*pos + 4).ok_or(FontError::UnexpectedEof)?;
            *pos += 4;
            let raw = i32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            Ok(Some(raw as f32 * (1.0 / 65_536.0)))
        }
        _ => Ok(None),
    }
}

#[inline]
fn strip_width<'a>(stack: &'a [f32], has_width: &mut bool, expected: usize) -> &'a [f32] {
    let args = if !*has_width && stack.len() == expected + 1 { &stack[1..] } else { stack };
    *has_width = true;
    args
}

#[inline]
fn consume_stem_args(stack: &mut Vec<f32>, has_width: &mut bool, num_stems: &mut usize) {
    // Integer division drops any leading odd width operand: `(2k + 1) / 2 == k`.
    *has_width = true;
    *num_stems = num_stems.saturating_add(stack.len() / 2);
    stack.clear();
}

fn load_region_scalars(
    ctx: &CharStringCtx<'_>,
    vsindex: u16,
    scalars: &mut Vec<f32>,
) -> Result<usize, FontError> {
    let store = ctx.vstore.ok_or(FontError::InvalidCharString)?;
    store
        .region_scalars(vsindex, ctx.coords, scalars)?
        .ok_or(FontError::InvalidCharString)
}

fn apply_blend(
    stack: &mut Vec<f32>,
    scalars: &[f32],
    region_count: usize,
    max_stack: usize,
) -> Result<(), FontError> {
    let raw_n = stack.pop().ok_or(FontError::InvalidCharString)?;
    let n = usize::try_from(round_f32_to_i32(raw_n)).map_err(|_| FontError::InvalidCharString)?;
    if n == 0 || n > max_stack {
        return Err(FontError::InvalidCharString);
    }
    let total = n
        .checked_mul(region_count.checked_add(1).ok_or(FontError::Overflow)?)
        .ok_or(FontError::Overflow)?;
    if stack.len() < total {
        return Err(FontError::InvalidCharString);
    }
    let base = stack.len() - total;
    let deltas = base + n;
    for i in 0..n {
        let mut acc = stack[base + i];
        for j in 0..region_count {
            let s = scalars.get(j).copied().unwrap_or(0.0);
            acc += stack[deltas + i * region_count + j] * s;
        }
        stack[base + i] = acc;
    }
    stack.truncate(base + n);
    Ok(())
}

fn emit_rrcurve<S: OutlineSink + ?Sized>(args: &[f32], pen: &mut Pen<'_, S>) -> Result<(), FontError> {
    if args.len() < 6 || args.len() % 6 != 0 {
        return Err(FontError::InvalidCharString);
    }
    for c in args.chunks_exact(6) {
        pen.rcurve(c[0], c[1], c[2], c[3], c[4], c[5]);
    }
    Ok(())
}

fn emit_vv_or_hh<S: OutlineSink + ?Sized>(
    args: &[f32],
    horiz: bool,
    pen: &mut Pen<'_, S>,
) -> Result<(), FontError> {
    let n = args.len();
    if n < 4 || (n % 4 != 0 && n % 4 != 1) {
        return Err(FontError::InvalidCharString);
    }
    let mut i = 0;
    let mut first_off = if n % 4 == 1 {
        i = 1;
        args[0]
    } else {
        0.0
    };
    while i < n {
        if horiz {
            pen.rcurve(args[i], first_off, args[i + 1], args[i + 2], args[i + 3], 0.0);
        } else {
            pen.rcurve(first_off, args[i], args[i + 1], args[i + 2], 0.0, args[i + 3]);
        }
        first_off = 0.0;
        i += 4;
    }
    Ok(())
}

fn emit_alt_curves<S: OutlineSink + ?Sized>(
    args: &[f32],
    mut horiz: bool,
    pen: &mut Pen<'_, S>,
) -> Result<(), FontError> {
    let n = args.len();
    if n < 4 || (n % 4 != 0 && n % 4 != 1) {
        return Err(FontError::InvalidCharString);
    }
    let mut i = 0;
    while i < n {
        let extra = n - i == 5;
        if horiz {
            let dx3 = if extra { args[i + 4] } else { 0.0 };
            pen.rcurve(args[i], 0.0, args[i + 1], args[i + 2], dx3, args[i + 3]);
        } else {
            let dy3 = if extra { args[i + 4] } else { 0.0 };
            pen.rcurve(0.0, args[i], args[i + 1], args[i + 2], args[i + 3], dy3);
        }
        i += if extra { 5 } else { 4 };
        horiz = !horiz;
    }
    Ok(())
}

fn emit_hflex<S: OutlineSink + ?Sized>(a: &[f32], pen: &mut Pen<'_, S>) -> Result<(), FontError> {
    if a.len() < 7 {
        return Err(FontError::InvalidCharString);
    }
    pen.rcurve(a[0], 0.0, a[1], a[2], a[3], 0.0);
    pen.rcurve(a[4], 0.0, a[5], -a[2], a[6], 0.0);
    Ok(())
}

fn emit_flex<S: OutlineSink + ?Sized>(a: &[f32], pen: &mut Pen<'_, S>) -> Result<(), FontError> {
    if a.len() < 13 {
        return Err(FontError::InvalidCharString);
    }
    pen.rcurve(a[0], a[1], a[2], a[3], a[4], a[5]);
    pen.rcurve(a[6], a[7], a[8], a[9], a[10], a[11]);
    Ok(())
}

fn emit_hflex1<S: OutlineSink + ?Sized>(a: &[f32], pen: &mut Pen<'_, S>) -> Result<(), FontError> {
    if a.len() < 9 {
        return Err(FontError::InvalidCharString);
    }
    let dy6 = -(a[1] + a[3] + a[7]);
    pen.rcurve(a[0], a[1], a[2], a[3], a[4], 0.0);
    pen.rcurve(a[5], 0.0, a[6], a[7], a[8], dy6);
    Ok(())
}

fn emit_flex1<S: OutlineSink + ?Sized>(a: &[f32], pen: &mut Pen<'_, S>) -> Result<(), FontError> {
    if a.len() < 11 {
        return Err(FontError::InvalidCharString);
    }
    let sx = a[0] + a[2] + a[4] + a[6] + a[8];
    let sy = a[1] + a[3] + a[5] + a[7] + a[9];
    let (dx6, dy6) = if sx.abs() > sy.abs() { (a[10], -sy) } else { (-sx, a[10]) };
    pen.rcurve(a[0], a[1], a[2], a[3], a[4], a[5]);
    pen.rcurve(a[6], a[7], a[8], a[9], dx6, dy6);
    Ok(())
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::{CffScratch, CharStringCtx, evaluate, evaluate_dyn};
    use crate::cff::OffsetSink;
    use crate::cff::index::Index;
    use crate::error::FontError;
    use crate::outline::OutlineSink;

    #[derive(Debug, PartialEq)]
    enum Cmd {
        Move(f32, f32),
        Line(f32, f32),
        Quad(f32, f32, f32, f32),
        Curve(f32, f32, f32, f32, f32, f32),
        Close,
    }

    #[derive(Default)]
    struct RecordSink {
        cmds: Vec<Cmd>,
    }

    impl OutlineSink for RecordSink {
        fn move_to(&mut self, x: f32, y: f32) {
            self.cmds.push(Cmd::Move(x, y));
        }

        fn line_to(&mut self, x: f32, y: f32) {
            self.cmds.push(Cmd::Line(x, y));
        }

        fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
            self.cmds.push(Cmd::Quad(cx, cy, x, y));
        }

        fn curve_to(&mut self, c1x: f32, c1y: f32, c2x: f32, c2y: f32, x: f32, y: f32) {
            self.cmds.push(Cmd::Curve(c1x, c1y, c2x, c2y, x, y));
        }

        fn close(&mut self) {
            self.cmds.push(Cmd::Close);
        }
    }

    const fn enc(v: i32) -> u8 {
        (v + 139) as u8
    }

    #[test]
    fn seac_and_offset_sink_parity_through_evaluate_dyn() {
        let ctx = CharStringCtx {
            is_cff2: false,
            global_subrs: Index::empty(),
            local_subrs: Index::empty(),
            vstore: None,
            coords: &[],
            vsindex: 0,
        };
        // `adx = 12, ady = -4, bchar = 65 ('A'), achar = 66 ('B'), endchar`.
        let seac_prog = [enc(12), enc(-4), enc(65), enc(66), 14];
        // Base: `rmoveto(10, 20), rlineto(30, 0), endchar`.
        let base_prog = [enc(10), enc(20), 21, enc(30), enc(0), 5, 14];
        // Accent: `rmoveto(1, 2), rlineto(5, 6), rrcurveto(1, 2, 3, 4, 5, 6), endchar`.
        let accent_prog = [
            enc(1),
            enc(2),
            21,
            enc(5),
            enc(6),
            5,
            enc(1),
            enc(2),
            enc(3),
            enc(4),
            enc(5),
            enc(6),
            8,
            14,
        ];
        let expected = [
            Cmd::Move(10.0, 20.0),
            Cmd::Line(40.0, 20.0),
            Cmd::Close,
            Cmd::Move(13.0, -2.0),
            Cmd::Line(18.0, 4.0),
            Cmd::Curve(19.0, 6.0, 22.0, 10.0, 27.0, 16.0),
            Cmd::Close,
        ];

        // 1. Concrete sink + `OffsetSink` via generic `evaluate`.
        let mut scratch = CffScratch::new();
        let mut ops_generic = 0usize;
        let mut via_generic = RecordSink::default();
        let seac = evaluate(
            &seac_prog,
            &ctx,
            0,
            &mut ops_generic,
            false,
            &mut scratch,
            &mut via_generic,
        )
        .expect("seac header")
        .expect("seac payload");
        assert_eq!(
            (seac.adx, seac.ady, seac.bchar, seac.achar, seac.depth),
            (12.0, -4.0, 65, 66, 0),
        );
        assert!(
            evaluate(
                &base_prog,
                &ctx,
                seac.depth + 1,
                &mut ops_generic,
                true,
                &mut scratch,
                &mut via_generic,
            )
            .expect("base")
            .is_none()
        );
        let mut shifted = OffsetSink {
            inner: &mut via_generic,
            dx: seac.adx,
            dy: seac.ady,
        };
        assert!(
            evaluate(
                &accent_prog,
                &ctx,
                seac.depth + 1,
                &mut ops_generic,
                true,
                &mut scratch,
                &mut shifted,
            )
            .expect("accent")
            .is_none()
        );
        assert_eq!(via_generic.cmds.as_slice(), &expected);

        // 2. Unsized `&mut dyn OutlineSink` passed through `evaluate` (`?Sized` forwarder path).
        let mut ops_unsized = 0usize;
        let mut via_unsized = RecordSink::default();
        {
            let dyn_sink: &mut dyn OutlineSink = &mut via_unsized;
            let s = evaluate(
                &seac_prog,
                &ctx,
                0,
                &mut ops_unsized,
                false,
                &mut scratch,
                dyn_sink,
            )
            .expect("seac header")
            .expect("seac payload");
            assert!(
                evaluate(
                    &base_prog,
                    &ctx,
                    s.depth + 1,
                    &mut ops_unsized,
                    true,
                    &mut scratch,
                    dyn_sink,
                )
                .expect("base")
                .is_none()
            );
            let mut shifted = OffsetSink {
                inner: dyn_sink,
                dx: s.adx,
                dy: s.ady,
            };
            let shifted_dyn: &mut dyn OutlineSink = &mut shifted;
            assert!(
                evaluate(
                    &accent_prog,
                    &ctx,
                    s.depth + 1,
                    &mut ops_unsized,
                    true,
                    &mut scratch,
                    shifted_dyn,
                )
                .expect("accent")
                .is_none()
            );
        }
        assert_eq!(via_unsized.cmds.as_slice(), &expected);
        assert_eq!(ops_unsized, ops_generic);

        // 3. Direct `evaluate_dyn` call.
        let mut ops_direct = 0usize;
        let mut via_direct = RecordSink::default();
        let s = evaluate_dyn(
            &seac_prog,
            &ctx,
            0,
            &mut ops_direct,
            false,
            &mut scratch,
            &mut via_direct,
        )
        .expect("seac header")
        .expect("seac payload");
        assert!(
            evaluate_dyn(
                &base_prog,
                &ctx,
                s.depth + 1,
                &mut ops_direct,
                true,
                &mut scratch,
                &mut via_direct,
            )
            .expect("base")
            .is_none()
        );
        let mut shifted = OffsetSink {
            inner: &mut via_direct,
            dx: s.adx,
            dy: s.ady,
        };
        assert!(
            evaluate_dyn(
                &accent_prog,
                &ctx,
                s.depth + 1,
                &mut ops_direct,
                true,
                &mut scratch,
                &mut shifted,
            )
            .expect("accent")
            .is_none()
        );
        assert_eq!(via_direct.cmds.as_slice(), &expected);
        assert_eq!(ops_direct, ops_generic);

        // Nested `seac` (`in_seac = true`) remains rejected.
        let mut ops_nested = 0usize;
        assert_eq!(
            evaluate_dyn(
                &seac_prog,
                &ctx,
                1,
                &mut ops_nested,
                true,
                &mut scratch,
                &mut via_direct,
            )
            .unwrap_err(),
            FontError::InvalidCharString,
        );
    }

    fn eval_cmds(program: &[u8], is_cff2: bool) -> Result<Vec<Cmd>, FontError> {
        let ctx = CharStringCtx {
            is_cff2,
            global_subrs: Index::empty(),
            local_subrs: Index::empty(),
            vstore: None,
            coords: &[],
            vsindex: 0,
        };
        let mut scratch = CffScratch::new();
        let mut ops = 0usize;
        let mut sink = RecordSink::default();
        assert!(evaluate(program, &ctx, 0, &mut ops, false, &mut scratch, &mut sink)?.is_none());
        Ok(sink.cmds)
    }

    #[test]
    fn strip_width_and_stem_counts_match_cff1_and_cff2() {
        // CFF1 strips a single leading width operand on the first moveto.
        assert_eq!(eval_cmds(&[enc(99), enc(15), 4, 14], false).unwrap(), [Cmd::Move(0.0, 15.0), Cmd::Close]);
        assert_eq!(eval_cmds(&[enc(15), 4, 14], false).unwrap(), [Cmd::Move(0.0, 15.0), Cmd::Close]);
        assert_eq!(eval_cmds(&[enc(99), enc(12), 22, 14], false).unwrap(), [Cmd::Move(12.0, 0.0), Cmd::Close]);
        assert_eq!(eval_cmds(&[enc(12), 22, 14], false).unwrap(), [Cmd::Move(12.0, 0.0), Cmd::Close]);
        assert_eq!(
            eval_cmds(&[enc(99), enc(10), enc(-5), 21, 14], false).unwrap(),
            [Cmd::Move(10.0, -5.0), Cmd::Close],
        );

        // Width is stripped at most once; subsequent moves keep operand 0.
        assert_eq!(
            eval_cmds(&[enc(99), enc(10), 22, enc(5), enc(6), enc(7), 21, 14], false).unwrap(),
            [Cmd::Move(10.0, 0.0), Cmd::Close, Cmd::Move(15.0, 6.0), Cmd::Close],
        );

        // Odd-count stem operators also mark width consumed so later movetos do not strip.
        assert_eq!(
            eval_cmds(&[enc(50), enc(10), enc(20), 1, enc(3), enc(4), enc(99), 21, 14], false).unwrap(),
            [Cmd::Move(3.0, 4.0), Cmd::Close],
        );

        // `(2k + 1) / 2 == k` preserves exact hintmask byte length across the 8/9-stem boundary.
        let mut prog8 = Vec::from([enc(77)]);
        for _ in 0..16 {
            prog8.push(enc(1));
        }
        prog8.extend_from_slice(&[1, 19, 0xFF, enc(8), 22, 14]);
        assert_eq!(eval_cmds(&prog8, false).unwrap(), [Cmd::Move(8.0, 0.0), Cmd::Close]);

        let mut prog9 = Vec::from([enc(77)]);
        for _ in 0..18 {
            prog9.push(enc(1));
        }
        prog9.extend_from_slice(&[19, 0xFF, 0x80, enc(9), 4, 14]);
        assert_eq!(eval_cmds(&prog9, false).unwrap(), [Cmd::Move(0.0, 9.0), Cmd::Close]);

        // CFF2 carries no inline width, so extra leading operands stay unstripped.
        assert_eq!(eval_cmds(&[enc(7), enc(20), 4], true).unwrap(), [Cmd::Move(0.0, 7.0), Cmd::Close]);
        assert_eq!(eval_cmds(&[enc(7), enc(20), 22], true).unwrap(), [Cmd::Move(7.0, 0.0), Cmd::Close]);
        assert_eq!(eval_cmds(&[enc(7), enc(8), enc(20), 21], true).unwrap(), [Cmd::Move(7.0, 8.0), Cmd::Close]);

        // Underflow on each moveto variant still returns `InvalidCharString`.
        assert_eq!(eval_cmds(&[4], false).unwrap_err(), FontError::InvalidCharString);
        assert_eq!(eval_cmds(&[22], false).unwrap_err(), FontError::InvalidCharString);
        assert_eq!(eval_cmds(&[enc(1), 21], false).unwrap_err(), FontError::InvalidCharString);
        assert_eq!(eval_cmds(&[enc(1), 21], true).unwrap_err(), FontError::InvalidCharString);
    }
}
