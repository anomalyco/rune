#![forbid(unsafe_code)]
//! Strict SVG path `d` grammar, segment-count, and coordinate-bound validator.
//!
//! Parses explicit and implicit repeated commands (`M -> L`, `m -> l`), compact arc flags
//! (`a 5 5 0 015 5`), scientific notation, and adjacent sign/decimal runs (`1-2`, `.5.5`),
//! rejecting non-finite numbers, raw coordinates or accumulated relative positions outside
//! `±limits.max_coord`, and total segments (including implicit repeats) above
//! `limits.max_path_commands`.

use super::{SvgDiagnostic, SvgDiagnosticKind, SvgLimits};

const MAX_ARC_ROT_DEG: f64 = 36_000.0;

pub(super) fn validate_path_data(d: &str, limits: &SvgLimits) -> Result<String, SvgDiagnostic> {
    if d.len() > limits.max_path_bytes {
        return Err(limit_err(format!(
            "SVG path data exceeds {} byte limit",
            limits.max_path_bytes
        )));
    }
    for b in d.bytes() {
        let ok = is_command(b)
            || matches!(
                b,
                b'0'..=b'9'
                    | b'e'
                    | b'E'
                    | b'.'
                    | b'+'
                    | b'-'
                    | b','
                    | b' '
                    | b'\t'
                    | b'\r'
                    | b'\n'
            );
        if !ok {
            return Err(invalid_err("invalid character in SVG path d attribute"));
        }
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
        match active {
            b'Z' | b'z' => {
                cur = sub;
                last_quad_ctrl = None;
                cmd = Some(active);
            }
            b'M' | b'm' => {
                let (x, y) = p.read_pair(first_comma)?;
                cur = p.step_point(cur, x, y, active == b'm')?;
                sub = cur;
                last_quad_ctrl = None;
                cmd = Some(if active == b'M' { b'L' } else { b'l' });
            }
            b'L' | b'l' => {
                let (x, y) = p.read_pair(first_comma)?;
                cur = p.step_point(cur, x, y, active == b'l')?;
                last_quad_ctrl = None;
                cmd = Some(active);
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
                cur = p.step_point(cur, x, y, active == b't')?;
                last_quad_ctrl = Some(cp);
                cmd = Some(active);
            }
            b'H' | b'h' => {
                let x = p.read_coord(first_comma)?;
                let nx = if active == b'h' { cur.0 + x } else { x };
                p.check_coord(nx)?;
                cur.0 = nx;
                last_quad_ctrl = None;
                cmd = Some(active);
            }
            b'V' | b'v' => {
                let y = p.read_coord(first_comma)?;
                let ny = if active == b'v' { cur.1 + y } else { y };
                p.check_coord(ny)?;
                cur.1 = ny;
                last_quad_ctrl = None;
                cmd = Some(active);
            }
            b'S' | b's' => {
                let rel = active == b's';
                let (x1, y1) = p.read_pair(first_comma)?;
                let _ = p.step_point(cur, x1, y1, rel)?;
                let (x, y) = p.read_pair(true)?;
                cur = p.step_point(cur, x, y, rel)?;
                last_quad_ctrl = None;
                cmd = Some(active);
            }
            b'Q' | b'q' => {
                let rel = active == b'q';
                let (x1, y1) = p.read_pair(first_comma)?;
                let cp = p.step_point(cur, x1, y1, rel)?;
                let (x, y) = p.read_pair(true)?;
                cur = p.step_point(cur, x, y, rel)?;
                last_quad_ctrl = Some(cp);
                cmd = Some(active);
            }
            b'C' | b'c' => {
                let rel = active == b'c';
                let (x1, y1) = p.read_pair(first_comma)?;
                let _ = p.step_point(cur, x1, y1, rel)?;
                let (x2, y2) = p.read_pair(true)?;
                let _ = p.step_point(cur, x2, y2, rel)?;
                let (x, y) = p.read_pair(true)?;
                cur = p.step_point(cur, x, y, rel)?;
                last_quad_ctrl = None;
                cmd = Some(active);
            }
            b'A' | b'a' => {
                let rel = active == b'a';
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
                last_quad_ctrl = None;
                cmd = Some(active);
            }
            _ => return Err(invalid_err("invalid command in SVG path d attribute")),
        }
    }

    if segments == 0 {
        return Err(invalid_err("empty SVG path d attribute"));
    }
    Ok(d.trim().to_owned())
}

struct PathParser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    max_c: f64,
}

impl PathParser<'_> {
    fn skip_wsp(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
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

    fn read_flag(&mut self) -> Result<u8, SvgDiagnostic> {
        self.skip_sep(true);
        match self.bytes.get(self.pos) {
            Some(&b @ (b'0' | b'1')) => {
                self.pos += 1;
                Ok(b - b'0')
            }
            _ => Err(invalid_err("invalid arc flag in SVG path d attribute")),
        }
    }

    fn read_number(&mut self, allow_comma: bool) -> Result<f64, SvgDiagnostic> {
        self.skip_sep(allow_comma);
        let start = self.pos;
        if matches!(self.bytes.get(self.pos), Some(b'+' | b'-')) {
            self.pos += 1;
        }
        let int_start = self.pos;
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
            self.pos += 1;
        }
        let has_int = self.pos > int_start;
        let mut has_frac = false;
        if self.bytes.get(self.pos) == Some(&b'.') {
            self.pos += 1;
            let frac_start = self.pos;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
            has_frac = self.pos > frac_start;
        }
        if !has_int && !has_frac {
            return Err(invalid_err("malformed number in SVG path d attribute"));
        }
        if matches!(self.bytes.get(self.pos), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.bytes.get(self.pos), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let exp_start = self.pos;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
            if self.pos == exp_start {
                return Err(invalid_err("malformed exponent in SVG path d attribute"));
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

    fn check_coord(&self, v: f64) -> Result<(), SvgDiagnostic> {
        if !v.is_finite() || !(v as f32).is_finite() || v.abs() > self.max_c {
            return Err(limit_err(format!(
                "SVG path coordinate exceeds ±{} limit",
                self.max_c
            )));
        }
        Ok(())
    }

    fn read_coord(&mut self, allow_comma: bool) -> Result<f64, SvgDiagnostic> {
        let v = self.read_number(allow_comma)?;
        self.check_coord(v)?;
        Ok(v)
    }

    fn read_pair(&mut self, allow_comma: bool) -> Result<(f64, f64), SvgDiagnostic> {
        let x = self.read_coord(allow_comma)?;
        let y = self.read_coord(true)?;
        Ok((x, y))
    }

    fn step_point(
        &self,
        cur: (f64, f64),
        x: f64,
        y: f64,
        rel: bool,
    ) -> Result<(f64, f64), SvgDiagnostic> {
        let (nx, ny) = if rel { (cur.0 + x, cur.1 + y) } else { (x, y) };
        self.check_coord(nx)?;
        self.check_coord(ny)?;
        Ok((nx, ny))
    }
}

fn is_command(b: u8) -> bool {
    matches!(
        b,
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
    )
}

fn invalid_err(msg: impl Into<String>) -> SvgDiagnostic {
    SvgDiagnostic::on_attr(SvgDiagnosticKind::InvalidValue, "path", "d", msg)
}

fn limit_err(msg: impl Into<String>) -> SvgDiagnostic {
    SvgDiagnostic::on_attr(SvgDiagnosticKind::LimitExceeded, "path", "d", msg)
}
