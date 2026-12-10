//! Rect and colour helpers shared by the gags.

use rune_fx::{Rect, Rgb, Shape, rgb};

use super::envelope::mix;

pub(super) fn center(r: Rect) -> [f32; 2] {
    [r.x + r.w * 0.5, r.y + r.h * 0.5]
}

pub(super) fn rounded(r: Rect, radius: f32) -> Shape {
    Shape::rounded(r.x, r.y, r.w, r.h, radius)
}

fn lin3(c: Rgb) -> [f32; 3] {
    c.0
}

/// Black-body-ish ramp for heating metal: dull red, orange, yellow-white.
pub(super) fn glow_of(h: f32) -> Rgb {
    let a = lin3(rgb(0x7a1204));
    let b = lin3(rgb(0xff4a12));
    let c = lin3(rgb(0xffb347));
    let k = h.clamp(0.0, 1.0);
    let (p, q, u) = if k < 0.6 { (a, b, k / 0.6) } else { (b, c, (k - 0.6) / 0.4) };
    Rgb([mix(p[0], q[0], u), mix(p[1], q[1], u), mix(p[2], q[2], u)])
}

/// Signed distance to a rounded rect and the nearest point on its border.
pub(super) fn border_point(r: Rect, radius: f32, p: [f32; 2]) -> (f32, [f32; 2]) {
    let c = center(r);
    let half = [r.w * 0.5 - radius, r.h * 0.5 - radius];
    let q = [p[0] - c[0], p[1] - c[1]];
    let cl = [q[0].clamp(-half[0], half[0]), q[1].clamp(-half[1], half[1])];
    let d = [q[0] - cl[0], q[1] - cl[1]];
    let len = d[0].hypot(d[1]);
    if len > 1e-3 {
        let n = [d[0] / len, d[1] / len];
        (len - radius, [c[0] + cl[0] + n[0] * radius, c[1] + cl[1] + n[1] * radius])
    } else {
        // Inside the core: push out to the nearest side.
        let dx = half[0] + radius - q[0].abs();
        let dy = half[1] + radius - q[1].abs();
        if dx < dy {
            (-dx, [c[0] + q[0].signum() * (half[0] + radius), p[1]])
        } else {
            (-dy, [p[0], c[1] + q[1].signum() * (half[1] + radius)])
        }
    }
}

pub(super) fn arc_shape(a: [f32; 2], b: [f32; 2]) -> Shape {
    let x = a[0].min(b[0]);
    let y = a[1].min(b[1]);
    Shape::rounded(x, y, (a[0] - b[0]).abs().max(2.0), (a[1] - b[1]).abs().max(2.0), 0.0)
}
