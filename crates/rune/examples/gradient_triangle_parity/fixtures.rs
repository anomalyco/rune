//! Deterministic sparkline and stress fixtures for the isolated banded 2-stop
//! linear gradient triangle parity gate.

use std::f32::consts::PI;

use rune::shape::Gradient;
use rune::{Color, Shape, oklch};

/// Optional enclosing soft-fade + rounded clip container for a fixture.
#[derive(Clone, Copy)]
pub struct ClipBox {
    pub origin_pt: [f32; 2],
    pub size_pt: [f32; 2],
    pub soft_fade: f32,
    pub rounded_radius: f32,
}

/// One positioned gradient-filled canvas inside a fixture.
#[derive(Clone)]
pub struct CanvasItem {
    pub origin_pt: [f32; 2],
    pub size_pt: [f32; 2],
    pub shape: Shape,
}

/// One headless parity & triangle-reduction fixture.
#[derive(Clone)]
pub struct Fixture {
    pub name: &'static str,
    pub description: &'static str,
    pub viewport_pt: (f32, f32),
    pub scale: f32,
    pub bg: Color,
    pub pixel_snap: bool,
    pub clip_box: Option<ClipBox>,
    pub items: Vec<CanvasItem>,
    pub test_continuous_control: bool,
    pub test_multi_format: bool,
}

/// Generates a deterministic Busybody-style sparkline fill polygon (top polyline + bottom closure)
/// inside `[pad_x, w - pad_x] x [top_y, bottom_y]`.
fn sparkline_polygon(w: f32, top_y: f32, bottom_y: f32, samples: usize, seed: u32) -> Vec<[f32; 2]> {
    let span_y = (bottom_y - top_y).max(1.0);
    let phase_a = (seed as f32) * 0.73 + 0.4;
    let phase_b = (seed as f32) * 1.37 + 1.1;
    let base_level = 0.25 + ((seed % 7) as f32) * 0.08;
    let amp = 0.22 + ((seed % 5) as f32) * 0.06;

    let mut pts = Vec::with_capacity(samples + 2);
    for i in 0..samples {
        let u = i as f32 / (samples - 1) as f32;
        let x = u * w;
        let wave = (u * 5.2 + phase_a).sin() * 0.55
            + (u * 13.7 + phase_b).cos() * 0.30
            + (u * 29.0 + phase_a * 2.1).sin() * 0.15;
        // Inject occasional sharp CPU-spike peaks like real process histories.
        let spike = if (i + (seed as usize * 7)) % 23 == 11 { 0.28 } else { 0.0 };
        let norm = (base_level + wave * amp + spike).clamp(0.05, 0.96);
        let y = bottom_y - norm * span_y;
        pts.push([x, y]);
    }
    pts.push([w, bottom_y]);
    pts.push([0.0, bottom_y]);
    pts
}

fn sparkline_shape(w: f32, h: f32, samples: usize, seed: u32, accent: Color) -> Shape {
    let top_y = 1.75;
    let bottom_y = (h - 1.75).max(top_y + 1.0);
    let pts = sparkline_polygon(w, top_y, bottom_y, samples, seed);
    let grad = Gradient::linear(
        [0.0, top_y],
        [0.0, bottom_y],
        [(0.0, accent.alpha(0.32)), (1.0, accent.alpha(0.01))],
    );
    Shape::new().fill_gradient(pts, grad)
}

/// Busybody 24 pt row chart (`136x24`, 60 samples, 20.5 px vertical ramp, 11 bands at 1x).
fn fixture_sparkline_row_24pt() -> Fixture {
    let accent = oklch(0.68, 0.16, 245.0);
    Fixture {
        name: "sparkline_row_24pt",
        description: "Busybody 136x24 row chart (60 pts, 20.5 px ramp, 11 bands, alpha 0.32->0.01)",
        viewport_pt: (160.0, 48.0),
        scale: 1.0,
        bg: oklch(0.14, 0.01, 260.0),
        pixel_snap: true,
        clip_box: None,
        items: vec![CanvasItem {
            origin_pt: [12.0, 12.0],
            size_pt: [136.0, 24.0],
            shape: sparkline_shape(136.0, 24.0, 60, 3, accent),
        }],
        test_continuous_control: false,
        test_multi_format: true,
    }
}

/// Full 65-row Busybody process table batch (65 distinct 136x24 row charts, 60 samples each)
/// to measure realistic aggregate ear eligibility % and triangle/byte reduction.
fn fixture_busybody_65_rows() -> Fixture {
    let cols = 5usize;
    let rows = 13usize;
    let cell_w = 144.0f32;
    let cell_h = 28.0f32;
    let pad = 8.0f32;
    let mut items = Vec::with_capacity(cols * rows);
    for idx in 0..(cols * rows) {
        let c = idx % cols;
        let r = idx / cols;
        let hue = match idx % 4 {
            0 => 245.0,
            1 => 155.0,
            2 => 45.0,
            _ => 310.0,
        };
        let accent = oklch(0.68, 0.16, hue);
        items.push(CanvasItem {
            origin_pt: [pad + c as f32 * cell_w, pad + r as f32 * cell_h],
            size_pt: [136.0, 24.0],
            shape: sparkline_shape(136.0, 24.0, 60, idx as u32 + 1, accent),
        });
    }
    Fixture {
        name: "busybody_65_row_charts",
        description: "65-row Busybody batch (65 x 136x24 charts, 3,900 samples)",
        viewport_pt: (pad * 2.0 + cols as f32 * cell_w, pad * 2.0 + rows as f32 * cell_h),
        scale: 1.0,
        bg: oklch(0.14, 0.01, 260.0),
        pixel_snap: true,
        clip_box: None,
        items,
        test_continuous_control: false,
        test_multi_format: false,
    }
}

/// Busybody 140 pt hero chart (`480x140`, 140 samples, ~30 bands at 1x).
fn fixture_sparkline_hero_140pt() -> Fixture {
    let accent = oklch(0.70, 0.18, 160.0);
    Fixture {
        name: "sparkline_hero_140pt",
        description: "Busybody 480x140 hero chart (140 pts, ~30 bands, alpha 0.32->0.01)",
        viewport_pt: (512.0, 168.0),
        scale: 1.0,
        bg: oklch(0.13, 0.01, 260.0),
        pixel_snap: true,
        clip_box: None,
        items: vec![CanvasItem {
            origin_pt: [16.0, 14.0],
            size_pt: [480.0, 140.0],
            shape: sparkline_shape(480.0, 140.0, 140, 17, accent),
        }],
        test_continuous_control: false,
        test_multi_format: true,
    }
}

/// Interior quantization control: opaque black->white over 8 device pixels (4 bands).
/// At x=0.5 legacy emits band 0 midpoint 0.125; continuous emits 0.0625 (~32 vs 16 UNORM8).
fn fixture_ramp_8px_bw() -> Fixture {
    let pts = vec![[0.0, 0.0], [8.0, 0.0], [8.0, 8.0], [0.0, 8.0]];
    let grad = Gradient::linear([0.0, 0.0], [8.0, 0.0], [(0.0, Color::BLACK), (1.0, Color::WHITE)]);
    Fixture {
        name: "ramp_8px_bw",
        description: "Interior quantization control: 8 px black->white (4 bands: 0.125 vs 0.0625)",
        viewport_pt: (16.0, 16.0),
        scale: 1.0,
        bg: Color { r: 0.2, g: 0.1, b: 0.3, a: 1.0 },
        pixel_snap: true,
        clip_box: None,
        items: vec![CanvasItem {
            origin_pt: [4.0, 4.0],
            size_pt: [8.0, 8.0],
            shape: Shape::new().fill_gradient(pts, grad),
        }],
        test_continuous_control: true,
        test_multi_format: true,
    }
}

/// Rotated polygon + angled linear gradient + fractional origin + 1.25x HiDPI scale (`pixel_snap(false)`).
fn fixture_rotated_fractional() -> Fixture {
    let base_pts = vec![
        [10.0, 8.0],
        [94.0, 12.0],
        [104.0, 62.0],
        [58.0, 48.0],
        [14.0, 70.0],
    ];
    let grad = Gradient::linear(
        [10.0, 8.0],
        [104.0, 70.0],
        [
            (0.0, Color { r: 0.92, g: 0.28, b: 0.20, a: 0.85 }),
            (1.0, Color { r: 0.18, g: 0.56, b: 0.96, a: 0.45 }),
        ],
    );
    let shape = Shape::new().fill_gradient(base_pts, grad).rotated(0.37, [56.0, 40.0]);
    Fixture {
        name: "rotated_fractional_125x",
        description: "Rotated concave polygon + angled ramp at fractional origin (1.25x, unsnapped)",
        viewport_pt: (144.0, 108.0),
        scale: 1.25,
        bg: oklch(0.16, 0.01, 250.0),
        pixel_snap: false,
        clip_box: None,
        items: vec![CanvasItem {
            origin_pt: [11.35, 9.65],
            size_pt: [120.0, 88.0],
            shape,
        }],
        test_continuous_control: false,
        test_multi_format: true,
    }
}

/// Sliver and before-stop tip cull counterexample:
/// 1) Exact unsnapped triangle with tip (20.5, 10.499), base (10.5, 20.499)..(30.5, 20.499) and
///    horizontal first cut at y=10.501 (before-stop tip doubled area ~8e-6 < AREA_EPS = 1e-4).
/// 2) Thin near-degenerate sliver ear inside the ramp.
fn fixture_slivers_and_tip() -> Fixture {
    let tip_poly = vec![[20.5, 10.499], [30.5, 20.499], [10.5, 20.499]];
    let tip_grad = Gradient::linear(
        [20.5, 10.501],
        [20.5, 22.501],
        [
            (0.0, Color { r: 0.95, g: 0.20, b: 0.15, a: 1.0 }),
            (1.0, Color { r: 0.15, g: 0.85, b: 0.45, a: 1.0 }),
        ],
    );

    let sliver_poly = vec![[44.2, 6.1], [76.8, 6.25], [60.4, 24.7], [44.22, 6.14]];
    let sliver_grad = Gradient::linear(
        [44.0, 6.0],
        [77.0, 25.0],
        [
            (0.0, Color { r: 0.96, g: 0.78, b: 0.14, a: 0.9 }),
            (1.0, Color { r: 0.24, g: 0.36, b: 0.92, a: 0.25 }),
        ],
    );

    let shape = Shape::new()
        .fill_gradient(tip_poly, tip_grad)
        .fill_gradient(sliver_poly, sliver_grad);
    Fixture {
        name: "slivers_and_before_stop_tip",
        description: "Sliver and before-stop tip cull counterexample (unsnapped)",
        viewport_pt: (96.0, 40.0),
        scale: 1.0,
        bg: Color { r: 0.08, g: 0.09, b: 0.12, a: 1.0 },
        pixel_snap: false,
        clip_box: None,
        items: vec![CanvasItem {
            origin_pt: [0.0, 0.0],
            size_pt: [96.0, 40.0],
            shape,
        }],
        test_continuous_control: false,
        test_multi_format: false,
    }
}

/// Hard/soft edge combinations, reversed axes (bottom-to-top, right-to-left), shared 45-deg
/// diagonal passing through pixel centres, and soft-fade + rounded clip (`clip_soft` + `clip_rounded`).
fn fixture_hard_soft_and_clip() -> Fixture {
    // Concave star-chevron with interior hard edges and boundary soft edges under vertical ramp.
    let chevron = vec![
        [2.0, 2.0],
        [48.0, 20.0],
        [88.0, 2.0],
        [88.0, 66.0],
        [48.0, 46.0],
        [2.0, 66.0],
    ];
    // Reversed bottom-to-top vertical gradient (`axis.y < 0`, tests `!higher_owns_tie`).
    let rev_vert = Gradient::linear(
        [48.0, 66.0],
        [48.0, 2.0],
        [
            (0.0, Color { r: 0.14, g: 0.80, b: 0.62, a: 0.78 }),
            (1.0, Color { r: 0.86, g: 0.28, b: 0.74, a: 0.34 }),
        ],
    );

    // Exact 32x32 square split along 45-deg hard diagonal through pixel centres (x+0.5, y+0.5),
    // with right-to-left horizontal gradient (`axis.x < 0`).
    let sq = vec![[100.0, 12.0], [132.0, 12.0], [132.0, 44.0], [100.0, 44.0]];
    let rev_horiz = Gradient::linear_angle(
        -PI * 0.5,
        [
            (0.0, Color { r: 0.94, g: 0.55, b: 0.12, a: 0.88 }),
            (1.0, Color { r: 0.22, g: 0.42, b: 0.94, a: 0.42 }),
        ],
    );

    let shape = Shape::new()
        .fill_gradient(chevron, rev_vert)
        .fill_gradient(sq, rev_horiz);
    Fixture {
        name: "hard_soft_edges_and_clip",
        description: "Reversed axes, shared 45-deg hard diagonal, soft-fade + rounded clip",
        viewport_pt: (160.0, 84.0),
        scale: 1.0,
        bg: oklch(0.15, 0.01, 260.0),
        pixel_snap: true,
        clip_box: Some(ClipBox {
            origin_pt: [10.0, 8.0],
            size_pt: [140.0, 68.0],
            soft_fade: 6.0,
            rounded_radius: 10.0,
        }),
        items: vec![CanvasItem {
            origin_pt: [10.0, 8.0],
            size_pt: [140.0, 68.0],
            shape,
        }],
        test_continuous_control: false,
        test_multi_format: true,
    }
}

/// AA clipped sub-fan counterexample: 8x8 square at (2.0, 2.125) (vertices CW from top-left)
/// with a vertical opaque black->white ramp over black. At pixel center (9.5, 2.5), the legacy
/// clipped sub-fan gives AA coverage 1.0 while the unclipped whole ear gives 0.875 (RGB 32 vs 28).
fn fixture_aa_subfan_fractional_8x8() -> Fixture {
    let pts = vec![[2.0, 2.125], [10.0, 2.125], [10.0, 10.125], [2.0, 10.125]];
    let grad = Gradient::linear(
        [2.0, 2.125],
        [2.0, 10.125],
        [(0.0, Color::BLACK), (1.0, Color::WHITE)],
    );
    Fixture {
        name: "aa_subfan_fractional_8x8",
        description: "AA sub-fan counterexample: 8x8 at (2.0, 2.125) vertical black->white over black",
        viewport_pt: (16.0, 16.0),
        scale: 1.0,
        bg: Color::BLACK,
        pixel_snap: false,
        clip_box: None,
        items: vec![CanvasItem {
            origin_pt: [0.0, 0.0],
            size_pt: [16.0, 16.0],
            shape: Shape::new().fill_gradient(pts, grad),
        }],
        test_continuous_control: false,
        test_multi_format: true,
    }
}

/// f32 ULP precision counterexample: 128x128 square at (0, 0) with vertical black->white axis
/// y = -16_777_200.0 ..= 16_777_232.0. The legacy midpoint cut lands at y = 16.0, while shader
/// f32 `t` at pixel center y = 15.5 rounds to 0.5 and picks band 48 instead of 47.
fn fixture_ulp_large_axis_128x128() -> Fixture {
    let pts = vec![[0.0, 0.0], [128.0, 0.0], [128.0, 128.0], [0.0, 128.0]];
    let grad = Gradient::linear(
        [0.0, -16_777_200.0],
        [0.0, 16_777_232.0],
        [(0.0, Color::BLACK), (1.0, Color::WHITE)],
    );
    Fixture {
        name: "ulp_large_axis_128x128",
        description: "f32 ULP counterexample: 128x128 at (0,0) with axis y=-16777200..16777232",
        viewport_pt: (128.0, 128.0),
        scale: 1.0,
        bg: Color::BLACK,
        pixel_snap: false,
        clip_box: None,
        items: vec![CanvasItem {
            origin_pt: [0.0, 0.0],
            size_pt: [128.0, 128.0],
            shape: Shape::new().fill_gradient(pts, grad),
        }],
        test_continuous_control: false,
        test_multi_format: true,
    }
}

/// Returns the complete deterministic fixture suite for the parity research gate.
pub fn all_fixtures() -> Vec<Fixture> {
    vec![
        fixture_sparkline_row_24pt(),
        fixture_busybody_65_rows(),
        fixture_sparkline_hero_140pt(),
        fixture_ramp_8px_bw(),
        fixture_aa_subfan_fractional_8x8(),
        fixture_ulp_large_axis_128x128(),
        fixture_rotated_fractional(),
        fixture_slivers_and_tip(),
        fixture_hard_soft_and_clip(),
    ]
}