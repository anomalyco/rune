//! SVG `d` path data serialization for [`DiagramPathSpec`].

use std::fmt::Write as _;

use super::{DiagramPathSpec, PathCommand};

impl DiagramPathSpec {
    /// Appends SVG `d` path commands shifted by `offset` into `out`, preserving exact curves.
    ///
    /// Returns without modifying `out` when the path is empty, contains non-finite coordinates,
    /// has a non-finite `offset`, overflows to a non-finite shifted coordinate, or emits a drawing
    /// command before an initial `MoveTo` (preventing malformed SVG path grammar). Normalizes
    /// `-0` to `0` and trims redundant trailing fractional zeros past 3 decimal places.
    pub fn write_svg_path_data(&self, out: &mut String, offset: [f32; 2]) {
        if !self.0.finite || !offset[0].is_finite() || !offset[1].is_finite() || self.0.commands.is_empty() {
            return;
        }
        let shifted_ok = |p: [f32; 2]| (p[0] + offset[0]).is_finite() && (p[1] + offset[1]).is_finite();
        let mut seen_move = false;
        for &cmd in &self.0.commands {
            match cmd {
                PathCommand::MoveTo(p) => {
                    if !shifted_ok(p) { return; }
                    seen_move = true;
                }
                PathCommand::LineTo(p) => {
                    if !seen_move || !shifted_ok(p) { return; }
                }
                PathCommand::QuadTo(c, p) => {
                    if !seen_move || !shifted_ok(c) || !shifted_ok(p) { return; }
                }
                PathCommand::CubicTo(c1, c2, p) => {
                    if !seen_move || !shifted_ok(c1) || !shifted_ok(c2) || !shifted_ok(p) { return; }
                }
                PathCommand::Close => {
                    if !seen_move { return; }
                }
            }
        }
        let fmt_pt = |p: [f32; 2], s: &mut String| {
            write_svg_num(s, p[0] + offset[0]);
            s.push(',');
            write_svg_num(s, p[1] + offset[1]);
        };
        for &cmd in &self.0.commands {
            match cmd {
                PathCommand::MoveTo(p) => { out.push('M'); fmt_pt(p, out); }
                PathCommand::LineTo(p) => { out.push('L'); fmt_pt(p, out); }
                PathCommand::QuadTo(c, p) => { out.push('Q'); fmt_pt(c, out); out.push(' '); fmt_pt(p, out); }
                PathCommand::CubicTo(c1, c2, p) => {
                    out.push('C');
                    fmt_pt(c1, out);
                    out.push(' ');
                    fmt_pt(c2, out);
                    out.push(' ');
                    fmt_pt(p, out);
                }
                PathCommand::Close => out.push('Z'),
            }
        }
    }
}

fn write_svg_num(out: &mut String, v: f32) {
    let v = if v == 0.0 { 0.0 } else { v };
    let start = out.len();
    write!(out, "{v:.3}").ok();
    if out[start..].contains('.') {
        while out.ends_with('0') {
            out.pop();
        }
        if out.ends_with('.') {
            out.pop();
        }
    }
    if &out[start..] == "-0" {
        out.truncate(start);
        out.push('0');
    }
}
