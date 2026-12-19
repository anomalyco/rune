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
    let hole = [117.0, 117.0, 1083.0, 683.0];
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
    let e = 10.5 + 0.5 + 0.5 + 1.0;
    let hole = [40.0 + e, 20.0 + e, 1041.0 - e, 821.0 - e];
    let total: f32 = bands.iter().map(|&b| area(b)).sum();
    assert_eq!(total, area(quad) - area(hole));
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
    let hole = [271.0, 51.0, 1249.0, 829.0];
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
