//! Pure-vector [`Shape`] icon glyphs for panel controls (requires no SVG/resvg feature).

use rune::{Color, LineCap, Shape};

/// Cardinal orientation for [`chevron_shape`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ChevronDir {
    Up,
    Down,
    Left,
    Right,
}

fn chevron_pts(size: f32, dir: ChevronDir, dx: f32) -> Vec<[f32; 2]> {
    let s = size / 16.0;
    match dir {
        ChevronDir::Up => vec![
            [dx + 4.5 * s, 9.5 * s],
            [dx + 8.0 * s, 6.5 * s],
            [dx + 11.5 * s, 9.5 * s],
        ],
        ChevronDir::Down => vec![
            [dx + 4.5 * s, 6.5 * s],
            [dx + 8.0 * s, 9.5 * s],
            [dx + 11.5 * s, 6.5 * s],
        ],
        ChevronDir::Left => vec![
            [dx + 9.5 * s, 4.5 * s],
            [dx + 6.5 * s, 8.0 * s],
            [dx + 9.5 * s, 11.5 * s],
        ],
        ChevronDir::Right => vec![
            [dx + 6.5 * s, 4.5 * s],
            [dx + 9.5 * s, 8.0 * s],
            [dx + 6.5 * s, 11.5 * s],
        ],
    }
}

/// Pure-vector symmetric chevron drawn via [`Shape`] in the requested cardinal direction
/// (no SVG/resvg or rotated GPU layer required).
pub(super) fn chevron_shape(size: f32, color: Color, dir: ChevronDir) -> Shape {
    Shape::new().stroke_with(chevron_pts(size, dir, 0.0), false, 1.15, LineCap::Round, color)
}

/// Side-by-side LTR/RTL horizontal chevron strip (`2 * size × size`): `[0..size]` holds `ltr_dir`
/// and `[size..2 * size]` holds `rtl_dir`. Placed at `absolute(0.0, 0.0)` inside a `size × size`
/// `.clip_soft(0.0)` box, Rune's `Flow::Rtl` layout mirrors the strip to `x = -size`, exposing
/// `rtl_dir` in RTL and `ltr_dir` in LTR with zero rotated GPU layers.
pub(super) fn chevron_rtl_pair_shape(
    size: f32,
    color: Color,
    ltr_dir: ChevronDir,
    rtl_dir: ChevronDir,
) -> Shape {
    Shape::new()
        .stroke_with(chevron_pts(size, ltr_dir, 0.0), false, 1.15, LineCap::Round, color)
        .stroke_with(chevron_pts(size, rtl_dir, size), false, 1.15, LineCap::Round, color)
}

pub(super) fn close_shape(size: f32, color: Color) -> Shape {
    let m = size * 0.27;
    let hi = size - m;
    Shape::new()
        .line([m, m], [hi, hi], 1.15, LineCap::Round, color)
        .line([hi, m], [m, hi], 1.15, LineCap::Round, color)
}

pub(super) fn download_shape(size: f32, color: Color) -> Shape {
    let c = size * 0.5;
    let top = size * 0.18;
    let tip = size * 0.64;
    let arm = size * 0.22;
    let base = size * 0.82;
    let edge = size * 0.2;
    let far = size - edge;
    let head = vec![[c - arm, tip - arm], [c, tip], [c + arm, tip - arm]];
    Shape::new()
        .line([c, top], [c, tip], 1.2, LineCap::Round, color)
        .stroke_with(head, false, 1.2, LineCap::Round, color)
        .line([edge, base], [far, base], 1.2, LineCap::Round, color)
}

pub(super) fn pause_shape(size: f32, color: Color) -> Shape {
    let top = size * 0.22;
    let bot = size * 0.78;
    let lx = size * 0.35;
    let rx = size * 0.65;
    Shape::new()
        .line([lx, top], [lx, bot], 1.5, LineCap::Round, color)
        .line([rx, top], [rx, bot], 1.5, LineCap::Round, color)
}

pub(super) fn play_shape(size: f32, color: Color) -> Shape {
    let lx = size * 0.30;
    let rx = size * 0.78;
    let top = size * 0.22;
    let bot = size * 0.78;
    let mid = size * 0.5;
    Shape::new().fill(vec![[lx, top], [rx, mid], [lx, bot]], color)
}

pub(super) fn bolt_shape(size: f32, color: Color) -> Shape {
    let s = size / 16.0;
    let pts = vec![
        [9.0 * s, 1.8 * s],
        [3.6 * s, 9.0 * s],
        [7.8 * s, 9.0 * s],
        [7.0 * s, 14.2 * s],
        [12.4 * s, 7.0 * s],
        [8.2 * s, 7.0 * s],
    ];
    Shape::new().stroke_with(pts, true, 1.15, LineCap::Round, color)
}

pub(super) fn reset_shape(size: f32, color: Color) -> Shape {
    let s = size / 16.0;
    let cx = 8.0 * s;
    let cy = 8.0 * s;
    let r = 4.8 * s;
    let steps = 16usize;
    let a0 = 180.0f32.to_radians();
    let a1 = (-138.0f32).to_radians();
    let mut arc = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let a = a0 + (a1 - a0) * (i as f32 / steps as f32);
        let (sn, cs) = a.sin_cos();
        arc.push([cx + r * cs, cy + r * sn]);
    }
    let arrow = vec![[3.0 * s, 2.6 * s], [3.0 * s, 5.2 * s], [5.6 * s, 5.2 * s]];
    Shape::new()
        .stroke_with(arc, false, 1.15, LineCap::Round, color)
        .stroke_with(arrow, false, 1.15, LineCap::Round, color)
}

pub(super) fn copy_shape(size: f32, color: Color) -> Shape {
    let s = size / 16.0;
    let front = vec![
        [5.4 * s, 5.4 * s],
        [13.0 * s, 5.4 * s],
        [13.0 * s, 13.4 * s],
        [5.4 * s, 13.4 * s],
    ];
    let back = vec![
        [10.6 * s, 5.4 * s],
        [10.6 * s, 2.6 * s],
        [2.8 * s, 2.6 * s],
        [2.8 * s, 10.6 * s],
        [5.4 * s, 10.6 * s],
    ];
    Shape::new()
        .stroke_with(front, true, 1.1, LineCap::Round, color)
        .stroke_with(back, false, 1.1, LineCap::Round, color)
}

pub(super) fn dock_right_shape(size: f32, color: Color) -> Shape {
    let s = size / 16.0;
    let frame = vec![
        [2.2 * s, 2.8 * s],
        [13.8 * s, 2.8 * s],
        [13.8 * s, 13.2 * s],
        [2.2 * s, 13.2 * s],
    ];
    Shape::new()
        .stroke_with(frame, true, 1.1, LineCap::Round, color)
        .line(
            [10.0 * s, 2.8 * s],
            [10.0 * s, 13.2 * s],
            1.1,
            LineCap::Round,
            color,
        )
}

pub(super) fn dock_bottom_shape(size: f32, color: Color) -> Shape {
    let s = size / 16.0;
    let frame = vec![
        [2.2 * s, 2.8 * s],
        [13.8 * s, 2.8 * s],
        [13.8 * s, 13.2 * s],
        [2.2 * s, 13.2 * s],
    ];
    Shape::new()
        .stroke_with(frame, true, 1.1, LineCap::Round, color)
        .line(
            [2.2 * s, 10.0 * s],
            [13.8 * s, 10.0 * s],
            1.1,
            LineCap::Round,
            color,
        )
}

#[cfg(test)]
#[path = "icons_tests.rs"]
mod tests;
