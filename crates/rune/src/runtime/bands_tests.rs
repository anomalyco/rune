use super::*;
use crate::render::{KIND_RECT, KIND_SHADOW, NO_CLIP};

fn shadow(rect: [f32; 4], sigma: f32) -> Instance {
    Instance { rect, radii: [16.0; 4], fill: [0.0, 0.0, 0.0, 0.3], border: [0.0; 4], params: [0.0, KIND_SHADOW, sigma, 1.0], uv: [0.0; 4], clip: NO_CLIP, fade: [0; 4] }
}

/// Each band's window in absolute device px, as `base_vs` clamps the grown quad to it.
fn windows(out: &[Instance], grow: f32) -> Vec<[f32; 4]> {
    out.iter().map(|i| {
        let [x, y, w, h] = i.rect;
        let [u0, v0, u1, v1] = i.uv;
        assert!(u1 < 0.0, "every band carries the mark");
        [(x - grow).max(x + u0), (y - grow).max(y + v0), (x + w + grow).min(x - u1), (y + h + grow).min(y + v1)]
    }).collect()
}

fn area(r: [f32; 4]) -> f32 {
    (r[2] - r[0]).max(0.0) * (r[3] - r[1]).max(0.0)
}

#[test]
fn a_big_shadow_draws_as_four_bands_around_the_box() {
    let mut out = Vec::new();
    let caster = [100.0, 100.0, 1000.0, 600.0];
    push_shadow(&mut out, shadow([100.0, 104.0, 1000.0, 600.0], 4.0), caster, [16.0; 4]);
    assert_eq!(out.len(), 4);
    let grow = 4.0 * 3.0 + 1.0;
    let bands = windows(&out, grow);
    let quad = [100.0 - grow, 104.0 - grow, 1100.0 + grow, 704.0 + grow];
    let hole = [106.0, 106.0, 1094.0, 694.0];
    let total: f32 = bands.iter().map(|&b| area(b)).sum();
    assert_eq!(total, area(quad) - area(hole), "the bands tile the quad around the hole");
    for (a, b) in bands.iter().enumerate().flat_map(|(k, a)| bands[k + 1..].iter().map(move |b| (a, b))) {
        assert_eq!(area([a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])]), 0.0, "bands never overlap");
    }
    let whole = shadow([100.0, 104.0, 1000.0, 600.0], 4.0);
    assert!(out.iter().all(|i| (i.rect, i.radii, i.fill, i.params, i.clip) == (whole.rect, whole.radii, whole.fill, whole.params, whole.clip)), "each band shades as the whole did");
}

#[test]
fn a_small_shadow_stays_one_quad() {
    let mut out = Vec::new();
    push_shadow(&mut out, shadow([0.0, 2.0, 120.0, 80.0], 4.0), [0.0, 0.0, 120.0, 80.0], [8.0; 4]);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].uv, [0.0; 4]);
}

#[test]
fn a_shadow_with_a_hole_already_stays_one_quad() {
    let mut out = Vec::new();
    let inst = Instance { uv: [0.0, 0.0, 1000.0, 600.0], ..shadow([0.0, 0.0, 1000.0, 600.0], 4.0) };
    push_shadow(&mut out, inst, [0.0, 0.0, 1000.0, 600.0], [8.0; 4]);
    assert_eq!(out.len(), 1);
}

#[test]
fn a_big_border_ring_draws_as_bands_and_a_filled_box_never_asks() {
    let mut out = Vec::new();
    let ring = Instance { rect: [10.0, 10.0, 800.0, 500.0], radii: [-16.0; 4], fill: [0.0; 4], border: [1.0; 4], params: [1.0, KIND_RECT, 0.0, 1.0], uv: [0.0; 4], clip: NO_CLIP, fade: [0; 4] };
    push_ring(&mut out, ring);
    assert_eq!(out.len(), 4);
    let bands = windows(&out, 1.0);
    // Continuous corners reach K times their radius along each edge.
    let e = 16.0 * crate::render::CONTINUOUS_K + 1.0 + 0.5 + 1.0;
    let hole = [10.0 + e, 10.0 + e, 810.0 - e, 510.0 - e];
    let total: f32 = bands.iter().map(|&b| area(b)).sum();
    assert!((total - (area([9.0, 9.0, 811.0, 511.0]) - area(hole))).abs() < 1.0);
}

fn assert_disjoint(bands: &[[f32; 4]], label: &str) {
    for (k, a) in bands.iter().enumerate() {
        assert!(a[2] > a[0] && a[3] > a[1], "{label}: band {k} must be non-empty: {a:?}");
        for (j, b) in bands.iter().enumerate().skip(k + 1) {
            let overlap = area([a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])]);
            assert_eq!(overlap, 0.0, "{label}: bands {k} ({a:?}) and {j} ({b:?}) overlap");
        }
    }
}

#[test]
fn crisp_translucent_ring_emits_four_disjoint_bands_without_overlap() {
    let mut out = Vec::new();
    let ring = Instance {
        rect: [40.0, 20.0, 1001.0, 801.0],
        radii: [10.5; 4],
        fill: [0.0; 4],
        border: [0.16, 0.16, 0.16, 0.16],
        params: [0.5, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    };
    push_ring(&mut out, ring);
    assert_eq!(out.len(), 4);
    let bands = windows(&out, 1.0);
    assert_disjoint(&bands, "crisp 0.5px translucent ring");
    let quad = [39.0, 19.0, 1042.0, 822.0];
    let m = 0.5 + 0.5 + 1.0;
    let e = m + (10.5_f32 - m) * (1.0 - core::f32::consts::FRAC_1_SQRT_2);
    let hole = [40.0 + e, 20.0 + e, 40.0 + (1001.0 - e), 20.0 + (801.0 - e)];
    assert_eq!([bands[1][2], bands[0][3], bands[2][0], bands[3][1]], hole);
    let total: f32 = bands.iter().map(|&b| area(b)).sum();
    assert!((total - (area(quad) - area(hole))).abs() < 1.0);
    assert!(total < area(quad) * 0.10, "band area {total} must be << full quad {}", area(quad));
    assert!(out.iter().all(|i| (i.rect, i.radii, i.fill, i.border, i.params, i.clip, i.fade)
        == (ring.rect, ring.radii, ring.fill, ring.border, ring.params, ring.clip, ring.fade)));
}

#[test]
fn crisp_offset_shadow_bands_omit_occluded_sides_and_fail_closed() {
    let crisp_rect = |rect: [f32; 4], radii: [f32; 4]| Instance {
        rect,
        radii,
        fill: [0.06, 0.06, 0.06, 0.06],
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    };

    // Rounded r=10 opaque caster with -0.5 px Y offset: 4 thin disjoint bands with grow = 1.0.
    let mut out = Vec::new();
    let caster = [260.0, 40.0, 1000.0, 800.0];
    push_shadow(&mut out, crisp_rect([260.0, 39.5, 1000.0, 800.0], [10.0; 4]), caster, [10.0; 4]);
    assert_eq!(out.len(), 4);
    let bands = windows(&out, 1.0);
    assert_disjoint(&bands, "rounded -0.5px crisp shadow");
    let quad = [259.0, 38.5, 1261.0, 840.5];
    let hole = [264.0, 44.0, 1256.0, 836.0];
    let total: f32 = bands.iter().map(|&b| area(b)).sum();
    assert_eq!(total, area(quad) - area(hole));
    assert!(total < area(quad) * 0.10);

    // Square caster shifted up by 2 px: bottom edge is fully occluded, emitting 3 disjoint bands.
    out.clear();
    push_shadow(&mut out, crisp_rect([100.0, 98.0, 600.0, 400.0], [0.0; 4]), [100.0, 100.0, 600.0, 400.0], [0.0; 4]);
    assert_eq!(out.len(), 3, "occluded bottom side must be omitted");
    let bands_3 = windows(&out, 1.0);
    assert_disjoint(&bands_3, "3-band square shadow");
    assert_eq!(bands_3.iter().map(|&b| area(b)).sum::<f32>(), area([99.0, 97.0, 701.0, 499.0]) - area([101.0, 101.0, 699.0, 499.0]));

    // Square caster shifted (+4, +4): top and left edges are fully occluded, emitting 2 disjoint bands.
    out.clear();
    push_shadow(&mut out, crisp_rect([104.0, 104.0, 600.0, 400.0], [0.0; 4]), [100.0, 100.0, 600.0, 400.0], [0.0; 4]);
    assert_eq!(out.len(), 2, "occluded top and left sides must be omitted");
    let bands_2 = windows(&out, 1.0);
    assert_disjoint(&bands_2, "2-band square shadow");
    assert_eq!(bands_2.iter().map(|&b| area(b)).sum::<f32>(), area([103.0, 103.0, 705.0, 505.0]) - area([103.0, 103.0, 699.0, 499.0]));

    // When 0 < hx0 < 1 (x offset +0.5 on square caster -> hx0 = 0.5), left band nudges right edge to 1.0.
    out.clear();
    push_shadow(&mut out, crisp_rect([100.5, 100.0, 600.0, 400.0], [0.0; 4]), [100.0, 100.0, 600.0, 400.0], [0.0; 4]);
    assert_eq!(out.len(), 4);
    assert!(out.iter().all(|i| i.uv[2] <= -1.0));
    let bands_nudge = windows(&out, 1.0);
    assert_disjoint(&bands_nudge, "nudged left-edge band");
    assert_eq!(bands_nudge.iter().map(|&b| area(b)).sum::<f32>(), area([99.5, 99.0, 701.5, 501.0]) - area([101.5, 101.0, 699.0, 499.0]));

    // Fully occluded shadow (entire quad strictly inside caster safe interior) emits 0 instances.
    out.clear();
    push_shadow(&mut out, crisp_rect([120.0, 120.0, 300.0, 200.0], [0.0; 4]), [100.0, 100.0, 500.0, 400.0], [0.0; 4]);
    assert!(out.is_empty(), "fully occluded shadow quad should emit zero bands");

    // Non-finite rect fails closed to a single unbanded quad.
    out.clear();
    let bad = crisp_rect([f32::NAN, 0.0, 600.0, 400.0], [0.0; 4]);
    push_shadow_rel(&mut out, bad, [0.0, 0.0, 600.0, 400.0], [0.0; 4]);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].uv, [0.0; 4]);
}

#[test]
fn fractional_clip_fade_and_rounded_clip_preserve_cpu_boot_shadow_pixels() {
    use crate::pixels::ImageAtlas;
    use crate::render::cpu_boot::{self, Scene as CpuScene, Target as CpuTarget};
    use crate::render::pack_fade;
    use crate::text::Atlas;

    // A fractional left clip edge at x = 60.5 crosses inside the black caster [20..220, 20..180]:
    // pixel (60, 100) has 50% clip coverage on both shadow and caster, so omitting that pixel from
    // the shadow loses `shadow * 0.5 * (1 - 0.5)` visible light.
    let clip = [60.5, 20.0, 220.0, 180.0];
    let caster_rect = [20.0, 20.0, 200.0, 160.0];
    let shadow_inst = Instance {
        rect: [20.0, 19.5, 200.0, 160.0],
        radii: [0.0; 4],
        fill: [0.5, 0.5, 0.5, 0.5],
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip,
        fade: [0; 4],
    };
    let caster_inst = Instance {
        rect: caster_rect,
        radii: [0.0; 4],
        fill: [0.0, 0.0, 0.0, 1.0],
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip,
        fade: [0; 4],
    };

    let mut banded = Vec::new();
    push_shadow(&mut banded, shadow_inst, caster_rect, [0.0; 4]);
    assert_eq!(banded.len(), 4, "fractional clip shrinking hole still bands the safe interior");
    let bw = windows(&banded, 1.0);
    assert_disjoint(&bw, "fractional-clip crisp shadow");
    assert!(bw[1][2] >= 61.0, "left band must cover the 50%-clipped pixel x=60 (right edge >= 61.0): {:?}", bw[1]);
    banded.push(caster_inst);
    let unbanded = [shadow_inst, caster_inst];

    let atlas = Atlas::new();
    let images = ImageAtlas::default();
    let paint = |insts: &[Instance]| {
        let mut bgra = vec![0u8; 240 * 200 * 4];
        let scene = CpuScene::new(insts, &atlas, &images, (240, 200), [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(scene.needs_gpu(), None);
        cpu_boot::paint(&scene, &mut CpuTarget::new(&mut bgra, 240, 200), 1).expect("cpu_boot paints");
        bgra
    };
    let banded_px = paint(&banded);
    let unbanded_px = paint(&unbanded);
    assert_eq!(banded_px, unbanded_px, "fractional clip across caster interior must match unbanded bytes");
    let bleed_idx = (100 * 240 + 60) * 4;
    assert!(banded_px[bleed_idx] > 0, "pixel (60, 100) must retain visible shadow bleed through 50%-clipped caster");

    // Soft/faded clip, rounded clip (`fade[3] != 0`), and non-finite clip fail closed to 1 quad.
    let faded = Instance {
        fade: pack_fade([16.0, 0.0, 0.0, 0.0], [20.0, 20.0, 220.0, 180.0], [20.0, 20.0, 220.0, 180.0]),
        ..shadow_inst
    };
    let rounded = Instance { fade: [0, 0, 0, 10.0f32.to_bits()], ..shadow_inst };
    let nan_clip = Instance { clip: [f32::NAN, 20.0, 220.0, 180.0], ..shadow_inst };
    for (label, inst) in [("faded", faded), ("rounded clip", rounded), ("NaN clip", nan_clip)] {
        let mut out = Vec::new();
        push_shadow(&mut out, inst, caster_rect, [0.0; 4]);
        assert_eq!(out.len(), 1, "{label}: must fall back to unbanded shadow");
        assert_eq!(out[0].uv, [0.0; 4], "{label}: fallback must clear band uv");
    }
}

#[test]
fn own_clip_rounded_on_opaque_caster_keeps_crisp_offset_shadow_unbanded() {
    use crate::pixels::ImageAtlas;
    use crate::render::cpu_boot::{self, Scene as CpuScene, Target as CpuTarget};
    use crate::text::Atlas;
    use crate::{Color, Cx, Env, Runtime, Shadow, el};

    let shadow = Shadow { x: 0.0, y: -0.5, blur: 0.0, spread: 0.0, color: Color::WHITE.alpha(0.5), inset: false };
    let mut rt = Runtime::new(
        shadow,
        |&sh, _: &mut Cx<Shadow>| {
            el().size(240.0, 200.0).fill(Color::BLACK).child(
                el().absolute(0.0, 0.0)
                    .size(200.0, 160.0)
                    .fill(Color::BLACK)
                    .clip_rounded(40.0)
                    .box_shadow(sh),
            )
        },
        (240.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let banded: Vec<_> = rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Rect) && i.uv[2] < 0.0).collect();
    assert!(banded.is_empty(), "caster's own clip_rounded must keep crisp offset shadow unbanded");

    let atlas = Atlas::new();
    let images = ImageAtlas::default();
    let mut bgra = vec![0u8; 240 * 200 * 4];
    let scene = CpuScene::new(&rt.instances, &atlas, &images, (240, 200), rt.clear_color()).spatial_nodes(rt.spatial_nodes());
    assert_eq!(scene.needs_gpu(), None);
    cpu_boot::paint(&scene, &mut CpuTarget::new(&mut bgra, 240, 200), 1).expect("cpu_boot paints");
    let px = (11 * 240 + 11) * 4;
    assert!(
        bgra[px] >= 12 && bgra[px + 1] >= 12 && bgra[px + 2] >= 12,
        "corner pixel (11.5, 11.5) inside clip_rounded(40) must retain visible shadow bleed, got {:?}",
        &bgra[px..px + 4],
    );
}

fn ring_inst(rect: [f32; 4], radii: [f32; 4], bw: f32, feather: f32) -> Instance {
    Instance {
        rect,
        radii,
        fill: [0.0; 4],
        border: [0.85, 0.45, 0.25, 0.6],
        params: [bw, KIND_RECT, feather, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    }
}

fn circular_inset(r: f32, bw: f32, feather: f32) -> f32 {
    let m = bw.max(0.0) + feather.max(0.5) + 1.0;
    m + (r - m).max(0.0) * (1.0 - core::f32::consts::FRAC_1_SQRT_2)
}

#[test]
fn circular_and_overclamped_rings_band_with_reduced_area() {
    let mut circle = Vec::new();
    push_ring(&mut circle, ring_inst([0.0, 0.0, 500.0, 500.0], [250.0; 4], 2.0, 0.0));
    assert_eq!(circle.len(), 4, "500x500 circular ring must emit 4 bands");
    let bands = windows(&circle, 1.0);
    assert_disjoint(&bands, "500x500 circle");
    let e = circular_inset(250.0, 2.0, 0.0);
    let quad = [-1.0, -1.0, 501.0, 501.0];
    let hole = [e, e, 500.0 - e, 500.0 - e];
    let total: f32 = bands.iter().map(|&b| area(b)).sum();
    assert!((total - (area(quad) - area(hole))).abs() < 1.0);
    assert!(
        total < area(quad) * 0.53 && total > area(quad) * 0.50,
        "circular ring should shade ~52% of quad, got {:.1}%",
        total / area(quad) * 100.0,
    );

    // Over-clamped square radii clamp to min(w, h) * 0.5 and emit identical bands.
    let mut clamped_sq = Vec::new();
    push_ring(&mut clamped_sq, ring_inst([0.0, 0.0, 500.0, 500.0], [9999.0; 4], 2.0, 0.0));
    assert_eq!(clamped_sq.len(), 4);
    assert_eq!(
        clamped_sq.iter().map(|i| i.uv).collect::<Vec<_>>(),
        circle.iter().map(|i| i.uv).collect::<Vec<_>>(),
    );

    // Over-clamped stadium (pill) clamps to 100.0 and bands cleanly instead of shading the full rect.
    let mut stadium = Vec::new();
    push_ring(&mut stadium, ring_inst([10.0, 20.0, 600.0, 200.0], [9999.0; 4], 2.0, 0.0));
    assert_eq!(stadium.len(), 4);
    let sb = windows(&stadium, 1.0);
    assert_disjoint(&sb, "over-clamped stadium");
    let es = circular_inset(100.0, 2.0, 0.0);
    let s_quad = [9.0, 19.0, 611.0, 221.0];
    let s_hole = [10.0 + es, 20.0 + es, 10.0 + (600.0 - es), 20.0 + (200.0 - es)];
    assert_eq!([sb[1][2], sb[0][3], sb[2][0], sb[3][1]], s_hole);
    assert!((sb.iter().map(|&b| area(b)).sum::<f32>() - (area(s_quad) - area(s_hole))).abs() < 1.0);

    // Circular radius <= m collapses to the straight-edge inset m.
    let mut small_r = Vec::new();
    push_ring(&mut small_r, ring_inst([0.0, 0.0, 500.0, 500.0], [1.0; 4], 2.0, 0.0));
    assert_eq!(small_r.len(), 4);
    let srb = windows(&small_r, 1.0);
    assert_eq!([srb[1][2], srb[0][3], srb[2][0], srb[3][1]], [3.5, 3.5, 496.5, 496.5]);

    // Over-clamped continuous corners keep their conservative corner_extent inset (stays 1 quad).
    let mut cont = Vec::new();
    push_ring(&mut cont, ring_inst([0.0, 0.0, 500.0, 500.0], [-9999.0; 4], 2.0, 0.0));
    assert_eq!(cont.len(), 1);
    assert_eq!(cont[0].uv, [0.0; 4]);
}

#[test]
fn push_ring_mixed_radii_and_fail_closed_inputs() {
    let m = 2.0 + 0.5 + 1.0;

    // Mixed corners where the clamped circular corner (250) dominates continuous (-16) and square (0).
    let mut out = Vec::new();
    push_ring(&mut out, ring_inst([0.0, 0.0, 500.0, 500.0], [-16.0, 250.0, 0.0, 9999.0], 2.0, 0.0));
    assert_eq!(out.len(), 4);
    let e_circ = circular_inset(250.0, 2.0, 0.0);
    let bw = windows(&out, 1.0);
    assert_eq!([bw[1][2], bw[0][3], bw[2][0], bw[3][1]], [e_circ, e_circ, 500.0 - e_circ, 500.0 - e_circ]);

    // Mixed corners where the continuous corner (-60) dominates circular (200).
    out.clear();
    push_ring(&mut out, ring_inst([0.0, 0.0, 500.0, 500.0], [-60.0, 200.0, 0.0, 100.0], 2.0, 0.0));
    assert_eq!(out.len(), 4);
    let e_cont = corner_extent(-60.0) + m;
    let bw = windows(&out, 1.0);
    assert_eq!([bw[1][2], bw[0][3], bw[2][0], bw[3][1]], [e_cont, e_cont, 500.0 - e_cont, 500.0 - e_cont]);

    let base = ring_inst([0.0, 0.0, 500.0, 500.0], [250.0; 4], 2.0, 0.0);
    let bad_cases = [
        ("NaN radius", Instance { radii: [250.0, f32::NAN, 250.0, 250.0], ..base }),
        ("inf radius", Instance { radii: [f32::INFINITY; 4], ..base }),
        ("-inf radius", Instance { radii: [f32::NEG_INFINITY; 4], ..base }),
        ("NaN border width", Instance { params: [f32::NAN, KIND_RECT, 0.0, 1.0], ..base }),
        ("inf border width", Instance { params: [f32::INFINITY, KIND_RECT, 0.0, 1.0], ..base }),
        ("NaN feather", Instance { params: [2.0, KIND_RECT, f32::NAN, 1.0], ..base }),
        ("inf feather", Instance { params: [2.0, KIND_RECT, f32::INFINITY, 1.0], ..base }),
        ("NaN rect", Instance { rect: [f32::NAN, 0.0, 500.0, 500.0], ..base }),
        ("zero width", Instance { rect: [0.0, 0.0, 0.0, 500.0], ..base }),
        ("negative height", Instance { rect: [0.0, 0.0, 500.0, -4.0], ..base }),
        ("non-zero fill", Instance { fill: [0.0, 0.0, 0.0, 0.01], ..base }),
        ("NaN fill", Instance { fill: [f32::NAN, 0.0, 0.0, 0.0], ..base }),
        ("below MIN_HOLE circle", Instance { rect: [0.0, 0.0, 100.0, 100.0], radii: [50.0; 4], ..base }),
    ];
    for (label, inst) in bad_cases {
        out.clear();
        push_ring(&mut out, inst);
        assert_eq!(out.len(), 1, "{label}: must fail closed to 1 quad");
        assert_eq!(out[0].uv, [0.0; 4], "{label}: fallback must keep unbanded uv");
    }
}

#[test]
fn banded_circular_rings_match_unbanded_cpu_boot_pixels_byte_for_byte() {
    use crate::pixels::ImageAtlas;
    use crate::render::cpu_boot::{self, Scene as CpuScene, Target as CpuTarget};
    use crate::text::Atlas;
    use crate::{Color, Cx, Env, Runtime, Shadow, el};

    let (w, h) = (260u32, 260u32);
    let atlas = Atlas::new();
    let images = ImageAtlas::default();
    let paint = |insts: &[Instance]| {
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        let scene = CpuScene::new(insts, &atlas, &images, (w, h), [0.06, 0.08, 0.10, 1.0]);
        assert_eq!(scene.needs_gpu(), None);
        cpu_boot::paint(&scene, &mut CpuTarget::new(&mut bgra, w, h), 1).expect("cpu_boot paints");
        bgra
    };

    let mut cases = Vec::new();
    for bw in [0.5_f32, 2.0, 12.0] {
        for feather in [0.0_f32, 1.5, 4.0] {
            cases.push((
                format!("circle d/2 bw={bw} feather={feather}"),
                ring_inst([19.37, 17.63, 220.0, 220.0], [110.0; 4], bw, feather),
            ));
        }
    }
    cases.push(("opaque over-clamped square".into(), Instance {
        border: [1.0; 4],
        ..ring_inst([18.25, 18.75, 220.0, 220.0], [9999.0; 4], 2.0, 0.0)
    }));
    cases.push(("over-clamped stadium".into(), ring_inst([12.5, 38.25, 236.0, 180.0], [9999.0; 4], 3.0, 1.5)));
    cases.push(("asymmetric mixed radii".into(), ring_inst([19.3, 18.7, 220.0, 220.0], [110.0, 0.0, 9999.0, -18.0], 2.0, 1.0)));

    for (label, ring) in cases {
        let mut banded = Vec::new();
        push_ring(&mut banded, ring);
        assert_eq!(banded.len(), 4, "{label}: expected 4 bands");
        assert_eq!(paint(&banded), paint(&[ring]), "{label}: banded pixels must match unbanded bytes");
    }

    // Crisp zero-offset spread ring with unclamped sradii = radius + spread > 0.5 * min(w, h).
    let sh = Shadow { x: 0.0, y: 0.0, blur: 0.0, spread: 8.0, color: Color::WHITE.alpha(0.5), inset: false };
    let mut rt = Runtime::new(
        sh,
        |&sh, _: &mut Cx<Shadow>| {
            el().size(260.0, 260.0).fill(Color::BLACK).child(
                el().absolute(30.0, 30.0)
                    .size(200.0, 200.0)
                    .radius(150.0)
                    .fill(Color { r: 0.1, g: 0.2, b: 0.3, a: 1.0 })
                    .box_shadow(sh),
            )
        },
        (260.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let banded_rings = rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Rect) && i.uv[2] < 0.0).count();
    assert_eq!(banded_rings, 4, "crisp zero-offset circular spread shadow must emit 4 bands");
    let mut unbanded = Vec::with_capacity(rt.instances.len());
    for &inst in &rt.instances {
        if inst.kind() == Some(crate::render::Kind::Rect) && inst.uv[2] < 0.0 {
            let whole = Instance { uv: [0.0; 4], ..inst };
            if unbanded.last().is_none_or(|prev| bytemuck::bytes_of(prev) != bytemuck::bytes_of(&whole)) {
                unbanded.push(whole);
            }
        } else {
            unbanded.push(inst);
        }
    }
    let paint_rt = |insts: &[Instance]| {
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        let scene = CpuScene::new(insts, &rt.text.atlas, &rt.images, (w, h), rt.clear_color()).spatial_nodes(rt.spatial_nodes());
        assert_eq!(scene.needs_gpu(), None);
        cpu_boot::paint(&scene, &mut CpuTarget::new(&mut bgra, w, h), 1).expect("cpu_boot paints");
        bgra
    };
    assert_eq!(paint_rt(&rt.instances), paint_rt(&unbanded), "banded circular spread ring must match unbanded bytes");
}

#[test]
fn push_shadow_hole_frames_large_cutout_and_handles_edge_cases() {
    let hole_shadow = |rect: [f32; 4], uv: [f32; 4], hole_r: f32, clip: [f32; 4]| Instance {
        rect,
        radii: [16.0, 16.0, 16.0, hole_r],
        fill: [0.0, 0.0, 0.0, 0.4],
        border: [0.0; 4],
        params: [0.0, KIND_SHADOW, 12.0, 1.0],
        uv,
        clip,
        fade: [0; 4],
    };

    // 1. Large circular and continuous-corner holes emit 4 disjoint whole-pixel clip bands.
    for hole_r in [16.0_f32, -16.0] {
        let inst = hole_shadow([40.0, 48.0, 400.0, 300.0], [0.0, -8.0, 400.0, 300.0], hole_r, NO_CLIP);
        let mut out = Vec::new();
        push_shadow_hole(&mut out, inst, hole_r);
        assert_eq!(out.len(), 4, "hole_r={hole_r}: expected 4 frame bands");
        let e = if hole_r < 0.0 {
            (corner_extent(hole_r) + 1.0).ceil()
        } else {
            (1.0 + (hole_r - 1.0).max(0.0) * (1.0 - core::f32::consts::FRAC_1_SQRT_2)).ceil()
        };
        let (hx0, hy0, hx1, hy1) = (40.0 + e, 40.0 + e, 440.0 - e, 340.0 - e);
        assert_eq!(out[0].clip, [NO_CLIP[0], NO_CLIP[1], NO_CLIP[2], hy0]);
        assert_eq!(out[1].clip, [NO_CLIP[0], hy0, hx0, hy1]);
        assert_eq!(out[2].clip, [hx1, hy0, NO_CLIP[2], hy1]);
        assert_eq!(out[3].clip, [NO_CLIP[0], hy1, NO_CLIP[2], NO_CLIP[3]]);
        for (k, a) in out.iter().enumerate() {
            assert_eq!((a.rect, a.radii, a.uv, a.params), (inst.rect, inst.radii, inst.uv, inst.params));
            for b in &out[k + 1..] {
                let ov = [a.clip[0].max(b.clip[0]), a.clip[1].max(b.clip[1]), a.clip[2].min(b.clip[2]), a.clip[3].min(b.clip[3])];
                assert_eq!(area(ov), 0.0, "hole_r={hole_r}: frame clips must not overlap");
            }
        }
    }

    // 2. Partially clipped panel extending past left and bottom omits empty bands.
    let partial = hole_shadow([-40.0, 40.0, 400.0, 400.0], [0.0, 0.0, 400.0, 400.0], 12.0, [0.0, 0.0, 500.0, 300.0]);
    let mut out = Vec::new();
    push_shadow_hole(&mut out, partial, 12.0);
    assert_eq!(out.len(), 2, "only top and right bands remain when left and bottom are clipped away");
    assert_eq!(out[0].clip, [0.0, 0.0, 500.0, 45.0]);
    assert_eq!(out[1].clip, [355.0, 45.0, 500.0, 300.0]);

    // 3. Panel whose clear hole covers the entire clip emits zero shadow instances.
    let covered = hole_shadow([-50.0, -50.0, 600.0, 500.0], [0.0, 0.0, 600.0, 500.0], 10.0, [0.0, 0.0, 400.0, 300.0]);
    let mut out = Vec::new();
    push_shadow_hole(&mut out, covered, 10.0);
    assert!(out.is_empty(), "shadow wholly inside clear hole emits zero instances");

    // 4. Fractional outer clip preserves outer edges and keeps synthesized edges on whole pixels.
    let frac_clip = [10.25, 12.5, 480.75, 360.25];
    let frac = hole_shadow([40.25, 48.75, 300.0, 220.0], [0.0, -8.0, 300.0, 220.0], -16.0, frac_clip);
    let mut out = Vec::new();
    push_shadow_hole(&mut out, frac, -16.0);
    assert_eq!(out.len(), 4);
    assert_eq!(out[0].clip[0], frac_clip[0]);
    assert_eq!(out[0].clip[1], frac_clip[1]);
    assert_eq!(out[0].clip[2], frac_clip[2]);
    assert_eq!(out[0].clip[3].fract(), 0.0);
    assert_eq!(out[1].clip[2].fract(), 0.0);
    assert_eq!(out[2].clip[0].fract(), 0.0);
    assert_eq!(out[3].clip[1].fract(), 0.0);
    assert_eq!(out[3].clip[3], frac_clip[3]);

    // 5. Byte-for-byte CPU raster parity for fractional origin + fractional outer clip.
    let (w, h) = (500u32, 380u32);
    let rt = crate::Runtime::new((), |_, _: &mut crate::Cx<()>| crate::el().size(500.0, 380.0), (w as f32, h as f32), crate::Env::new(true, 1.0));
    let paint = |insts: &[Instance]| {
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        let scene = crate::render::cpu_boot::Scene::new(insts, &rt.text.atlas, &rt.images, (w, h), [1.0; 4]);
        crate::render::cpu_boot::paint(&scene, &mut crate::render::cpu_boot::Target::new(&mut bgra, w, h), 1)
            .expect("cpu_boot paints");
        bgra
    };
    assert_eq!(paint(&out), paint(&[frac]), "clip-framed hole shadow must match single quad byte-for-byte");

    // 6. Small, faded, no-hole, and non-finite inputs stay a single unframed instance.
    let base = hole_shadow([40.0, 40.0, 400.0, 300.0], [0.0, 0.0, 400.0, 300.0], 12.0, NO_CLIP);
    let cases = [
        (hole_shadow([40.0, 40.0, 104.0, 104.0], [0.0, 0.0, 104.0, 104.0], 12.0, NO_CLIP), 12.0),
        (Instance { fade: [1, 0, 0, 0], ..base }, 12.0),
        (Instance { uv: [0.0; 4], ..base }, 12.0),
        (Instance { clip: [0.0, 0.0, f32::INFINITY, 300.0], ..base }, 12.0),
        (Instance { clip: [0.0, 0.0, 1e35, 300.0], ..base }, 12.0),
        (base, f32::NAN),
    ];
    for (inst, r) in cases {
        let mut out = Vec::new();
        push_shadow_hole(&mut out, inst, r);
        assert_eq!(out.len(), 1);
        assert_eq!(bytemuck::bytes_of(&out[0]), bytemuck::bytes_of(&inst));
    }
}

#[test]
fn circular_pill_and_asymmetric_shadows_band_around_inscribed_interior() {
    let sd_circ = |px: f32, py: f32, rect: [f32; 4], r: f32| {
        let (hx, hy) = (rect[2] * 0.5, rect[3] * 0.5);
        let rc = r.min(hx.min(hy));
        let qx = (px - (rect[0] + hx)).abs() - hx + rc;
        let qy = (py - (rect[1] + hy)).abs() - hy + rc;
        qx.max(qy).min(0.0) + qx.max(0.0).hypot(qy.max(0.0)) - rc
    };

    // Large 1800x1800 circle (r = 900) with spread + offset cuts out its inscribed square.
    let caster = [0.0, 0.0, 1800.0, 1800.0];
    let sh = Instance { radii: [926.0; 4], ..shadow([-26.0, -20.0, 1852.0, 1852.0], 45.0) };
    let mut circle = Vec::new();
    push_shadow(&mut circle, sh, caster, [900.0; 4]);
    assert_eq!(circle.len(), 4, "large circular shadow must emit 4 bands");
    let grow = 45.0 * 3.0 + 1.0;
    let bw = windows(&circle, grow);
    assert_disjoint(&bw, "1800x1800 circle shadow");
    let hole = [bw[1][2], bw[0][3], bw[2][0], bw[3][1]];
    assert_eq!(hole, [265.0, 265.0, 1535.0, 1535.0]);
    for (cx, cy) in [(hole[0], hole[1]), (hole[2], hole[1]), (hole[2], hole[3]), (hole[0], hole[3])] {
        assert!(sd_circ(cx, cy, caster, 900.0) <= -1.0, "hole corner ({cx}, {cy}) must stay >= 1 px inside circle");
    }
    let quad = [-26.0 - grow, -20.0 - grow, 1826.0 + grow, 1832.0 + grow];
    let total: f32 = bw.iter().map(|&b| area(b)).sum();
    assert!((total - (area(quad) - area(hole))).abs() < 1.0);
    assert!(area(hole) > area([0.0, 0.0, 1800.0, 1800.0]) * 0.49, "inscribed hole skips ~50% of caster box");

    // Over-clamped radii clamp to min(w, h) * 0.5 and emit identical bands.
    let mut clamped = Vec::new();
    push_shadow(&mut clamped, sh, caster, [9999.0; 4]);
    assert_eq!(
        clamped.iter().map(|i| i.uv).collect::<Vec<_>>(),
        circle.iter().map(|i| i.uv).collect::<Vec<_>>(),
    );

    // Pill / stadium (600x200, r = 100 and over-clamped 9999) bands cleanly.
    let pill = [10.0, 20.0, 600.0, 200.0];
    let mut pill_out = Vec::new();
    push_shadow(&mut pill_out, shadow([10.0, 24.0, 600.0, 200.0], 8.0), pill, [9999.0; 4]);
    assert_eq!(pill_out.len(), 4, "600x200 pill shadow must emit 4 bands");
    let pb = windows(&pill_out, 8.0 * 3.0 + 1.0);
    assert_disjoint(&pb, "600x200 pill shadow");
    assert_eq!([pb[1][2], pb[0][3], pb[2][0], pb[3][1]], [40.0, 50.0, 580.0, 190.0]);

    // Asymmetric corners inset each edge by only its two adjacent corners (bottom sheet keeps 1 px).
    let sheet = [0.0, 0.0, 600.0, 400.0];
    let mut sheet_out = Vec::new();
    push_shadow(&mut sheet_out, shadow([0.0, 0.0, 600.0, 400.0], 10.0), sheet, [200.0, 200.0, 0.0, 0.0]);
    assert_eq!(sheet_out.len(), 4);
    let sb = windows(&sheet_out, 31.0);
    assert_disjoint(&sb, "asymmetric bottom-sheet shadow");
    assert_eq!([sb[1][2], sb[0][3], sb[2][0], sb[3][1]], [60.0, 60.0, 540.0, 399.0]);

    // Mixed circular + square + continuous corners keep `corner_extent` on the continuous corner.
    let mut mixed_out = Vec::new();
    push_shadow(&mut mixed_out, shadow([0.0, 0.0, 500.0, 400.0], 6.0), [0.0, 0.0, 500.0, 400.0], [120.0, 0.0, 80.0, -16.0]);
    assert_eq!(mixed_out.len(), 4);
    let mb = windows(&mixed_out, 19.0);
    assert_disjoint(&mb, "mixed-corner shadow");
    let e_bl = (corner_extent(-16.0) + 1.0).ceil();
    assert_eq!([mb[1][2], mb[0][3], mb[2][0], mb[3][1]], [36.0, 36.0, 475.0, 400.0 - e_bl]);

    // Continuous-corner circle keeps its conservative `corner_extent` inset (stays 1 quad).
    let mut cont = Vec::new();
    push_shadow(&mut cont, shadow([0.0, 0.0, 500.0, 500.0], 8.0), [0.0, 0.0, 500.0, 500.0], [-250.0; 4]);
    assert_eq!(cont.len(), 1);
    assert_eq!(cont[0].uv, [0.0; 4]);

    // Large circular cutout-hole shadow (`push_shadow_hole`) also frames around the inscribed square.
    for hole_r in [250.0_f32, 9999.0] {
        let inst = Instance {
            radii: [250.0, 250.0, 250.0, hole_r],
            uv: [0.0, 0.0, 500.0, 500.0],
            ..shadow([40.0, 40.0, 500.0, 500.0], 12.0)
        };
        let mut out = Vec::new();
        push_shadow_hole(&mut out, inst, hole_r);
        assert_eq!(out.len(), 4, "circular hole_r={hole_r} must emit 4 frame bands");
        assert_eq!([out[1].clip[2], out[0].clip[3], out[2].clip[0], out[3].clip[1]], [114.0, 114.0, 466.0, 466.0]);
    }

    // Non-finite radii / caster_rel, non-positive caster size, and below-MIN_HOLE circle fail closed.
    let base = shadow([0.0, 0.0, 500.0, 500.0], 8.0);
    let bad = [
        ("NaN radius", [0.0, 0.0, 500.0, 500.0], [250.0, f32::NAN, 250.0, 250.0]),
        ("inf radius", [0.0, 0.0, 500.0, 500.0], [f32::INFINITY; 4]),
        ("-inf radius", [0.0, 0.0, 500.0, 500.0], [f32::NEG_INFINITY; 4]),
        ("NaN caster_rel", [f32::NAN, 0.0, 500.0, 500.0], [0.0; 4]),
        ("zero width", [0.0, 0.0, 0.0, 500.0], [0.0; 4]),
        ("negative height", [0.0, 0.0, 500.0, -10.0], [0.0; 4]),
        ("small circle", [0.0, 0.0, 100.0, 100.0], [50.0; 4]),
    ];
    for (label, rel, radii) in bad {
        let mut out = Vec::new();
        push_shadow_rel(&mut out, base, rel, radii);
        assert_eq!(out.len(), 1, "{label}: must fail closed to 1 quad");
        assert_eq!(out[0].uv, [0.0; 4], "{label}: fallback must stay unbanded");
    }
}

#[test]
fn banded_circular_and_asymmetric_shadows_match_unbanded_cpu_boot_pixels() {
    use crate::pixels::ImageAtlas;
    use crate::render::cpu_boot::{self, Scene as CpuScene, Target as CpuTarget};
    use crate::text::Atlas;
    use crate::{Color, Cx, Env, Runtime, Shadow, el};

    let (w, h) = (280u32, 280u32);
    let atlas = Atlas::new();
    let images = ImageAtlas::default();
    let paint = |insts: &[Instance], size: (u32, u32)| {
        let mut bgra = vec![0u8; (size.0 * size.1 * 4) as usize];
        let scene = CpuScene::new(insts, &atlas, &images, size, [0.05, 0.06, 0.08, 1.0]);
        assert_eq!(scene.needs_gpu(), None);
        cpu_boot::paint(&scene, &mut CpuTarget::new(&mut bgra, size.0, size.1), 1).expect("cpu_boot paints");
        bgra
    };

    let cases: [(&str, [f32; 4], [f32; 4], [f32; 4], f32, bool); 5] = [
        ("circle soft offset+spread", [39.37, 37.63, 200.0, 200.0], [100.0; 4], [33.37, 35.63, 212.0, 212.0], 8.0, false),
        ("circle crisp offset", [40.25, 40.75, 200.0, 200.0], [9999.0; 4], [43.75, 38.25, 200.0, 200.0], 0.0, true),
        ("pill soft", [19.5, 59.25, 240.0, 160.0], [80.0; 4], [15.5, 63.25, 248.0, 168.0], 6.5, false),
        ("asymmetric sheet", [30.2, 35.8, 220.0, 200.0], [100.0, 100.0, 0.0, 0.0], [26.2, 39.8, 228.0, 208.0], 7.0, false),
        ("mixed circular+continuous", [35.4, 34.6, 210.0, 210.0], [105.0, 0.0, 9999.0, -18.0], [31.4, 36.6, 218.0, 218.0], 5.0, false),
    ];
    for (label, caster_rect, caster_radii, sh_rect, sigma, crisp) in cases {
        let sh_inst = Instance {
            rect: sh_rect,
            radii: caster_radii.map(|r| if r > 0.0 { r + 4.0 } else { r.abs() }),
            fill: [0.9, 0.85, 0.8, 0.9],
            border: [0.0; 4],
            params: [0.0, if crisp { KIND_RECT } else { KIND_SHADOW }, sigma, 1.0],
            uv: [0.0; 4],
            clip: NO_CLIP,
            fade: [0; 4],
        };
        let caster_inst = Instance {
            rect: caster_rect,
            radii: caster_radii,
            fill: [0.02, 0.03, 0.04, 1.0],
            border: [0.0; 4],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            uv: [0.0; 4],
            clip: NO_CLIP,
            fade: [0; 4],
        };
        let mut banded = Vec::new();
        push_shadow(&mut banded, sh_inst, caster_rect, caster_radii);
        assert_eq!(banded.len(), 4, "{label}: expected 4 shadow bands");
        banded.push(caster_inst);
        assert_eq!(paint(&banded, (w, h)), paint(&[sh_inst, caster_inst], (w, h)), "{label}: banded pixels must match unbanded bytes");
    }

    // Circular cutout-hole shadow with fractional origin and fractional outer clip.
    let hole_inst = Instance {
        rect: [34.25, 38.75, 210.0, 210.0],
        radii: [105.0, 105.0, 105.0, 100.0],
        fill: [0.85, 0.85, 0.85, 0.85],
        border: [0.0; 4],
        params: [0.0, KIND_SHADOW, 7.5, 1.0],
        uv: [5.0, 2.0, 200.0, 200.0],
        clip: [12.25, 14.5, 268.75, 266.25],
        fade: [0; 4],
    };
    let mut framed = Vec::new();
    push_shadow_hole(&mut framed, hole_inst, 100.0);
    assert_eq!(framed.len(), 4, "circular hole shadow must emit 4 clip-framed bands");
    assert_eq!(paint(&framed, (w, h)), paint(&[hole_inst], (w, h)), "circular hole shadow must match unframed bytes");

    // End-to-end Runtime parity across integer and fractional display scales.
    let sh = Shadow { x: 2.0, y: 4.0, blur: 12.0, spread: 4.0, color: Color::WHITE.alpha(0.75), inset: false };
    for scale in [1.0_f32, 1.25, 4.0 / 3.0, 1.5, 1.75, 2.0] {
        let mut rt = Runtime::new(
            sh,
            |&sh, _: &mut Cx<Shadow>| {
                el().size(220.0, 220.0).fill(Color::BLACK).child(
                    el().absolute(30.3, 28.7)
                        .size(160.0, 160.0)
                        .radius(80.0)
                        .fill(Color { r: 0.08, g: 0.12, b: 0.18, a: 1.0 })
                        .box_shadow(sh),
                )
            },
            (220.0, 220.0),
            Env::new(true, scale),
        );
        rt.frame(0.0);
        let band_count = rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Shadow) && i.uv[2] < 0.0).count();
        assert_eq!(band_count, 4, "scale={scale}: opaque circle shadow must emit 4 bands");
        let mut unbanded = Vec::with_capacity(rt.instances.len());
        for &inst in &rt.instances {
            if inst.kind() == Some(crate::render::Kind::Shadow) && inst.uv[2] < 0.0 {
                let whole = Instance { uv: [0.0; 4], ..inst };
                if unbanded.last().is_none_or(|prev| bytemuck::bytes_of(prev) != bytemuck::bytes_of(&whole)) {
                    unbanded.push(whole);
                }
            } else {
                unbanded.push(inst);
            }
        }
        let px_dim = (220.0 * scale).ceil() as u32;
        let paint_rt = |insts: &[Instance]| {
            let mut bgra = vec![0u8; (px_dim * px_dim * 4) as usize];
            let scene = CpuScene::new(insts, &rt.text.atlas, &rt.images, (px_dim, px_dim), rt.clear_color())
                .spatial_nodes(rt.spatial_nodes());
            assert_eq!(scene.needs_gpu(), None);
            cpu_boot::paint(&scene, &mut CpuTarget::new(&mut bgra, px_dim, px_dim), 1).expect("cpu_boot paints");
            bgra
        };
        assert_eq!(paint_rt(&rt.instances), paint_rt(&unbanded), "scale={scale}: banded circle shadow must match unbanded bytes");
    }
}
