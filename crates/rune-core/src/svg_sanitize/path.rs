#![forbid(unsafe_code)]
//! Strict SVG path `d` grammar, segment-count, and coordinate-bound validator.
//!
//! Parses explicit and implicit repeated commands (`M -> L`, `m -> l`), compact arc flags
//! (`a 5 5 0 015 5`), scientific notation, and adjacent sign/decimal runs (`1-2`, `.5.5`),
//! rejecting non-finite numbers, raw coordinates or accumulated relative positions outside
//! `±limits.max_coord`, and total segments (including implicit repeats) above
//! `limits.max_path_commands`.

use super::{SanitizeResult, SvgDiagnostic, SvgDiagnosticKind, SvgLimits};

const MAX_ARC_ROT_DEG: f64 = 36_000.0;
const MAX_FAST_F64_SIG: u8 = 15;
const MAX_FAST_F32_SIG: u8 = 7;
// Strictly below `core::num::dec2flt`'s 0x10000 exponent cap so huge exponents defer to `str::parse`.
const MAX_EXP_BEFORE_MUL: i32 = 0x1000;
const POW10_F32_MAX: usize = 10;
const POW10_F64_MAX: usize = 22;
const POW10_F64_LEN: usize = POW10_F64_MAX + 1;

/// Exact IEEE-754 binary64 powers of ten (`5^22 < 2^53 < 5^23`).
const POW10_F64: [f64; POW10_F64_LEN] = [
    1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16,
    1e17, 1e18, 1e19, 1e20, 1e21, 1e22,
];

pub(super) const PATH_VALID: u8 = 1 << 0;
pub(super) const PATH_CMD: u8 = 1 << 1;
pub(super) const PATH_WS: u8 = 1 << 2;

/// 256-byte SVG path `d` character-class table (all bytes `>= 0x80` are `0`; form feed `0x0c` is
/// marked `PATH_WS` to match `u8::is_ascii_whitespace` but excluded from `PATH_VALID`).
pub(super) const PATH_LUT: [u8; 256] = {
    let mut lut = [0u8; 256];
    let mut b = 0usize;
    while b < 256 {
        let byte = b as u8;
        let mut flags = 0u8;
        if matches!(
            byte,
            b'M' | b'm'
                | b'L'
                | b'l'
                | b'H'
                | b'h'
                | b'V'
                | b'v'
                | b'C'
                | b'c'
                | b'S'
                | b's'
                | b'Q'
                | b'q'
                | b'T'
                | b't'
                | b'A'
                | b'a'
                | b'Z'
                | b'z'
        ) {
            flags |= PATH_CMD | PATH_VALID;
        } else if matches!(
            byte,
            b'0'..=b'9' | b'e' | b'E' | b'.' | b'+' | b'-' | b',' | b' ' | b'\t' | b'\r' | b'\n'
        ) {
            flags |= PATH_VALID;
        }
        if byte.is_ascii_whitespace() {
            flags |= PATH_WS;
        }
        lut[b] = flags;
        b += 1;
    }
    lut
};

const _: () = {
    assert!(PATH_LUT.len() == 256);
    assert!(POW10_F32_MAX <= POW10_F64_MAX);
    assert!(POW10_F64_LEN == 23);
    assert!((PATH_LUT[b'\x0c' as usize] & PATH_VALID) == 0);
    assert!((PATH_LUT[b'\x0c' as usize] & PATH_WS) != 0);
    assert!((PATH_LUT[b'e' as usize] & PATH_CMD) == 0);
    assert!((PATH_LUT[b'e' as usize] & PATH_VALID) != 0);
    assert!(PATH_LUT[0x80] == 0);
    let mut valid = 0usize;
    let mut cmd = 0usize;
    let mut i = 0usize;
    while i < 256 {
        if (PATH_LUT[i] & PATH_VALID) != 0 {
            valid += 1;
        }
        if (PATH_LUT[i] & PATH_CMD) != 0 {
            cmd += 1;
        }
        i += 1;
    }
    assert!(valid == 40);
    assert!(cmd == 20);
};

/// Scans contiguous ASCII digits starting at `*pos`, folding up to `max_sig` significant digits
/// (ignoring leading zeros) into `mantissa`. Returns total digits consumed.
#[inline]
fn scan_digits(
    bytes: &[u8],
    pos: &mut usize,
    mantissa: &mut u64,
    sig: &mut u8,
    max_sig: u8,
) -> usize {
    let start = *pos;
    while *pos < bytes.len() {
        let d = bytes[*pos].wrapping_sub(b'0');
        if d > 9 {
            break;
        }
        if *mantissa != 0 || d != 0 {
            if *sig < max_sig {
                *mantissa = *mantissa * 10 + u64::from(d);
            }
            *sig = sig.saturating_add(1);
        }
        *pos += 1;
    }
    *pos - start
}

/// Scans an optional exponent sign followed by at least one ASCII digit, returning
/// `(value, negative, overflow)` or `None` when no digits follow.
#[inline]
fn scan_exponent(bytes: &[u8], pos: &mut usize) -> Option<(i32, bool, bool)> {
    let mut neg = false;
    if *pos < bytes.len() && (bytes[*pos] == b'-' || bytes[*pos] == b'+') {
        neg = bytes[*pos] == b'-';
        *pos += 1;
    }
    let dstart = *pos;
    let mut val = 0i32;
    let mut overflow = false;
    while *pos < bytes.len() {
        let d = bytes[*pos].wrapping_sub(b'0');
        if d > 9 {
            break;
        }
        if val < MAX_EXP_BEFORE_MUL {
            val = val * 10 + i32::from(d);
        } else {
            overflow = true;
        }
        *pos += 1;
    }
    (*pos > dstart).then_some((val, neg, overflow))
}

/// Parses a trimmed short decimal literal (`[-]d*[.d*][e[+-]d+]`) into the bit-exact nearest
/// finite IEEE-754 `f32`, or returns `None` to defer to `str::parse::<f32>()`.
///
/// Restricted to `<= 7` significant digits (`< 10^7 < 2^24`) and `|exp10| <= 10` (`5^10 < 2^24`)
/// so both operands are exact in binary32 and one `f32` multiply/divide avoids double rounding.
#[inline]
pub(super) fn parse_fast_f32(s: &str) -> Option<f32> {
    let bytes = s.as_bytes();
    let len = bytes.len();
    if len == 0 {
        return None;
    }
    let mut i = 0usize;
    let neg = if bytes[0] == b'-' || bytes[0] == b'+' {
        i = 1;
        bytes[0] == b'-'
    } else {
        false
    };
    let mut mantissa = 0u64;
    let mut sig = 0u8;
    let int_len = scan_digits(bytes, &mut i, &mut mantissa, &mut sig, MAX_FAST_F32_SIG);
    let frac_len = if i < len && bytes[i] == b'.' {
        i += 1;
        scan_digits(bytes, &mut i, &mut mantissa, &mut sig, MAX_FAST_F32_SIG)
    } else {
        0
    };
    if int_len == 0 && frac_len == 0 {
        return None;
    }
    let (exp_val, exp_neg, exp_overflow) = if i < len && (bytes[i] == b'e' || bytes[i] == b'E') {
        i += 1;
        scan_exponent(bytes, &mut i)?
    } else {
        (0, false, false)
    };
    if i != len || exp_overflow {
        return None;
    }
    if mantissa == 0 {
        return Some(if neg { -0.0 } else { 0.0 });
    }
    if sig > MAX_FAST_F32_SIG {
        return None;
    }
    let signed_exp = if exp_neg { -exp_val } else { exp_val };
    let exp10 = signed_exp.checked_sub(i32::try_from(frac_len).ok()?)?;
    let pow_idx = exp10.unsigned_abs() as usize;
    if pow_idx > POW10_F32_MAX {
        return None;
    }
    let p = POW10_F64[pow_idx] as f32;
    let mag = if exp10 >= 0 {
        mantissa as f32 * p
    } else {
        mantissa as f32 / p
    };
    Some(if neg { -mag } else { mag })
}

pub(super) fn validate_path_data<'a>(d: &'a str, limits: &SvgLimits) -> SanitizeResult<&'a str> {
    if d.len() > limits.max_path_bytes {
        return Err(limit_err(format!(
            "SVG path data exceeds {} byte limit",
            limits.max_path_bytes
        )));
    }
    if !d.bytes().all(|b| (PATH_LUT[b as usize] & PATH_VALID) != 0) {
        return Err(invalid_err("invalid character in SVG path d attribute"));
    }

    let mut p = PathParser {
        src: d,
        bytes: d.as_bytes(),
        pos: 0,
        max_c: f64::from(limits.max_coord),
    };
    let mut cur = (0.0f64, 0.0f64);
    let mut sub = (0.0f64, 0.0f64);
    let mut last_quad_ctrl: Option<(f64, f64)> = None;
    let mut segments = 0usize;
    let mut cmd: Option<u8> = None;

    loop {
        p.skip_wsp();
        let Some(&b) = p.bytes.get(p.pos) else {
            break;
        };
        let explicit = is_command(b);
        let active = if explicit {
            if segments == 0 && !matches!(b, b'M' | b'm') {
                return Err(invalid_err("SVG path d attribute must start with M or m"));
            }
            p.pos += 1;
            b
        } else {
            match cmd {
                Some(prev) if !matches!(prev, b'Z' | b'z') => prev,
                _ => return Err(invalid_err("unexpected coordinate in SVG path d attribute")),
            }
        };

        segments += 1;
        if segments > limits.max_path_commands {
            return Err(limit_err(format!(
                "SVG path exceeds {} command limit",
                limits.max_path_commands
            )));
        }

        let first_comma = !explicit;
        let rel = active.is_ascii_lowercase();
        cmd = Some(active);
        last_quad_ctrl = match active {
            b'Z' | b'z' => {
                cur = sub;
                None
            }
            b'M' | b'm' => {
                let (x, y) = p.read_pair(first_comma)?;
                cur = p.step_point(cur, x, y, rel)?;
                sub = cur;
                cmd = Some(if rel { b'l' } else { b'L' });
                None
            }
            b'L' | b'l' => {
                let (x, y) = p.read_pair(first_comma)?;
                cur = p.step_point(cur, x, y, rel)?;
                None
            }
            b'T' | b't' => {
                let cp = match last_quad_ctrl {
                    Some((qx, qy)) => {
                        let r = (2.0 * cur.0 - qx, 2.0 * cur.1 - qy);
                        p.check_coord(r.0)?;
                        p.check_coord(r.1)?;
                        r
                    }
                    None => cur,
                };
                let (x, y) = p.read_pair(first_comma)?;
                cur = p.step_point(cur, x, y, rel)?;
                Some(cp)
            }
            b'H' | b'h' => {
                let x = p.read_coord(first_comma)?;
                cur.0 = if rel { cur.0 + x } else { x };
                p.check_coord(cur.0)?;
                None
            }
            b'V' | b'v' => {
                let y = p.read_coord(first_comma)?;
                cur.1 = if rel { cur.1 + y } else { y };
                p.check_coord(cur.1)?;
                None
            }
            b'S' | b's' | b'Q' | b'q' | b'C' | b'c' => {
                // Control points: one for S/Q, two for C; only Q's feeds a following T.
                let (x1, y1) = p.read_pair(first_comma)?;
                let cp = p.step_point(cur, x1, y1, rel)?;
                if matches!(active, b'C' | b'c') {
                    let (x2, y2) = p.read_pair(true)?;
                    p.step_point(cur, x2, y2, rel)?;
                }
                let (x, y) = p.read_pair(true)?;
                cur = p.step_point(cur, x, y, rel)?;
                matches!(active, b'Q' | b'q').then_some(cp)
            }
            b'A' | b'a' => {
                let _rx = p.read_coord(first_comma)?;
                let _ry = p.read_coord(true)?;
                let rot = p.read_number(true)?;
                if rot.abs() > MAX_ARC_ROT_DEG {
                    return Err(limit_err("SVG path arc rotation out of bounds"));
                }
                p.read_flag()?;
                p.read_flag()?;
                let (x, y) = p.read_pair(true)?;
                cur = p.step_point(cur, x, y, rel)?;
                None
            }
            _ => return Err(invalid_err("invalid command in SVG path d attribute")),
        };
    }

    if segments == 0 {
        return Err(invalid_err("empty SVG path d attribute"));
    }
    Ok(d.trim())
}

struct PathParser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    max_c: f64,
}

impl PathParser<'_> {
    #[inline]
    fn skip_wsp(&mut self) {
        while self.pos < self.bytes.len() && (PATH_LUT[self.bytes[self.pos] as usize] & PATH_WS) != 0
        {
            self.pos += 1;
        }
    }

    fn skip_sep(&mut self, allow_comma: bool) {
        self.skip_wsp();
        if allow_comma && self.bytes.get(self.pos) == Some(&b',') {
            self.pos += 1;
            self.skip_wsp();
        }
    }

    fn read_flag(&mut self) -> SanitizeResult<u8> {
        self.skip_sep(true);
        match self.bytes.get(self.pos) {
            Some(&b @ (b'0' | b'1')) => {
                self.pos += 1;
                Ok(b - b'0')
            }
            _ => Err(invalid_err("invalid arc flag in SVG path d attribute")),
        }
    }

    fn read_number(&mut self, allow_comma: bool) -> SanitizeResult<f64> {
        self.skip_sep(allow_comma);
        let start = self.pos;
        let bytes = self.bytes;
        let mut i = start;
        let neg = if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            let is_neg = bytes[i] == b'-';
            i += 1;
            is_neg
        } else {
            false
        };
        let mut mantissa = 0u64;
        let mut sig = 0u8;
        let int_len = scan_digits(bytes, &mut i, &mut mantissa, &mut sig, MAX_FAST_F64_SIG);
        let frac_len = if i < bytes.len() && bytes[i] == b'.' {
            i += 1;
            scan_digits(bytes, &mut i, &mut mantissa, &mut sig, MAX_FAST_F64_SIG)
        } else {
            0
        };
        if int_len == 0 && frac_len == 0 {
            self.pos = i;
            return Err(invalid_err("malformed number in SVG path d attribute"));
        }
        let (exp_val, exp_neg, exp_overflow) =
            if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
                i += 1;
                let Some(exp) = scan_exponent(bytes, &mut i) else {
                    self.pos = i;
                    return Err(invalid_err("malformed exponent in SVG path d attribute"));
                };
                exp
            } else {
                (0, false, false)
            };
        self.pos = i;
        if !exp_overflow {
            if mantissa == 0 {
                return Ok(if neg { -0.0 } else { 0.0 });
            }
            // `mantissa < 10^15 < 2^53` and `POW10_F64[0..=22]` are exact in binary64, so one
            // IEEE-754 multiply/divide rounds once to 0.5 ULP and stays finite in `f32`.
            if sig <= MAX_FAST_F64_SIG {
                let signed_exp = if exp_neg { -exp_val } else { exp_val };
                if let Some(exp10) = i32::try_from(frac_len)
                    .ok()
                    .and_then(|f| signed_exp.checked_sub(f))
                {
                    let pow_idx = exp10.unsigned_abs() as usize;
                    if pow_idx <= POW10_F64_MAX {
                        let p = POW10_F64[pow_idx];
                        let mag = if exp10 >= 0 {
                            mantissa as f64 * p
                        } else {
                            mantissa as f64 / p
                        };
                        return Ok(if neg { -mag } else { mag });
                    }
                }
            }
        }
        let raw = &self.src[start..self.pos];
        let v: f64 = raw
            .parse()
            .map_err(|_| invalid_err(format!("invalid number {raw:?} in SVG path d attribute")))?;
        if !v.is_finite() || !(v as f32).is_finite() {
            return Err(limit_err(format!(
                "non-finite number {raw:?} in SVG path d attribute"
            )));
        }
        Ok(v)
    }

    fn check_coord(&self, v: f64) -> SanitizeResult<()> {
        if !v.is_finite() || !(v as f32).is_finite() || v.abs() > self.max_c {
            return Err(limit_err(format!(
                "SVG path coordinate exceeds ±{} limit",
                self.max_c
            )));
        }
        Ok(())
    }

    fn read_coord(&mut self, allow_comma: bool) -> SanitizeResult<f64> {
        let v = self.read_number(allow_comma)?;
        self.check_coord(v)?;
        Ok(v)
    }

    fn read_pair(&mut self, allow_comma: bool) -> SanitizeResult<(f64, f64)> {
        let x = self.read_coord(allow_comma)?;
        let y = self.read_coord(true)?;
        Ok((x, y))
    }

    fn step_point(&self, cur: (f64, f64), x: f64, y: f64, rel: bool) -> SanitizeResult<(f64, f64)> {
        let (nx, ny) = if rel { (cur.0 + x, cur.1 + y) } else { (x, y) };
        self.check_coord(nx)?;
        self.check_coord(ny)?;
        Ok((nx, ny))
    }
}

#[inline]
fn is_command(b: u8) -> bool {
    (PATH_LUT[b as usize] & PATH_CMD) != 0
}

#[cfg(test)]
pub(super) fn read_path_number(src: &str) -> SanitizeResult<(f64, usize)> {
    let mut p = PathParser {
        src,
        bytes: src.as_bytes(),
        pos: 0,
        max_c: f64::from(SvgLimits::MAX_COORD),
    };
    let v = p.read_number(false)?;
    Ok((v, p.pos))
}

#[cold]
#[inline(never)]
fn invalid_err(msg: impl Into<String>) -> Box<SvgDiagnostic> {
    SvgDiagnostic::err_attr(SvgDiagnosticKind::InvalidValue, "path", "d", msg)
}

#[cold]
#[inline(never)]
fn limit_err(msg: impl Into<String>) -> Box<SvgDiagnostic> {
    SvgDiagnostic::err_attr(SvgDiagnosticKind::LimitExceeded, "path", "d", msg)
}
