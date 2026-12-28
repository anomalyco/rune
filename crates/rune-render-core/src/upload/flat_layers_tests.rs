use bytemuck::Zeroable as _;

use crate::draw::RunKind;
use crate::draw::compact_glyph::{CompactGlyphPlan, MIN_COMPACT_GLYPH_RUN};
use crate::instance::{
    ClipCurve, Instance, KIND_GLYPH, KIND_RECT, Kind, LayerSpec, NO_CLIP, STOP_FADE_BIAS,
    pack_clip_radii, pack_fade, unpack_clip_radii, unpack_fade,
};
use crate::layers_core::fx_hooks::{has_fx_renderer_hooks, with_fx_renderer_hooks_refused};
use crate::instance::shader_consts;
use crate::upload::image_fast::SpanImageScan;
use crate::upload::{DiffOutcome, Uploads};

use super::{
    FlatDirtyEffect, flatten_layers_into, reconcile_dirty_spans, should_flatten_layers,
    sync_flattened_uploads,
};

fn solid_rect(rect: [f32; 4], fill: [f32; 4], clip: [f32; 4]) -> Instance {
    Instance {
        rect,
        fill,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip,
        ..Instance::zeroed()
    }
}

fn gray_glyph(rect: [f32; 4], fill: [f32; 4], clip: [f32; 4]) -> Instance {
    Instance {
        rect,
        fill,
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        uv: [0.0, 0.0, 0.0, 0.0],
        clip,
        ..Instance::zeroed()
    }
}

#[test]
fn should_flatten_respects_refusal_and_flat_core() {
    let rect = [solid_rect([0.0, 0.0, 10.0, 10.0], [1.0; 4], NO_CLIP)];
    let layered = [
        Instance::begin_layer([0.0, 0.0, 10.0, 10.0], NO_CLIP, LayerSpec::default()),
        rect[0],
        Instance::end_layer(),
    ];
    let stray = [Instance::end_layer()];

    with_fx_renderer_hooks_refused(|| {
        assert!(!has_fx_renderer_hooks());
        assert!(!should_flatten_layers(false, &rect));
        assert!(should_flatten_layers(false, &layered));
        assert!(should_flatten_layers(false, &stray));
    });
    assert!(should_flatten_layers(true, &layered));
    assert!(!should_flatten_layers(true, &rect));
}

#[test]
fn flattens_scroll_faded_filled_child_and_compacts_glyphs() {
    let clip = [0.0, 0.0, 120.0, 60.0];
    let fade = pack_fade([0.0, 0.0, 0.0, 14.0], clip, clip);
    let mut layer = Instance::begin_layer([0.0, 0.0, 120.0, 110.0], clip, LayerSpec::default());
    layer.fade = fade;

    let glyph_count = MIN_COMPACT_GLYPH_RUN + 2;
    let mut instances = Vec::with_capacity(glyph_count + 3);
    instances.push(layer);
    instances.push(solid_rect([0.0, 0.0, 120.0, 110.0], [0.0, 0.0, 1.0, 1.0], NO_CLIP));
    for i in 0..glyph_count {
        instances.push(gray_glyph(
            [12.0, 8.0 + (i as f32) * 10.0, 8.0, 6.0],
            [0.0, 1.0, 0.0, 1.0],
            NO_CLIP,
        ));
    }
    instances.push(Instance::end_layer());

    let mut out = Vec::new();
    let mut scopes = Vec::new();
    flatten_layers_into(&instances, [0.0; 2], &mut out, &mut scopes);

    assert_eq!(out.len(), instances.len());
    assert_eq!(scopes, vec![(0, (glyph_count + 2) as u32)]);

    for &marker_idx in &[0, glyph_count + 2] {
        let marker = &out[marker_idx];
        assert_eq!(marker.kind(), Some(Kind::Rect));
        assert_eq!(marker.clip, [0.0; 4]);
        assert_eq!(marker.rect, [0.0; 4]);
        assert_eq!(marker.fill, [0.0; 4]);
        assert_eq!(RunKind::of(marker), RunKind::RectFast);
    }

    let flat_rect = &out[1];
    assert_eq!(flat_rect.clip, clip);
    assert_eq!(flat_rect.fade, fade);
    assert_eq!(RunKind::of(flat_rect), RunKind::RectLarge);

    for g in &out[2..2 + glyph_count] {
        assert_eq!(g.kind(), Some(Kind::Glyph));
        assert_eq!(g.clip, clip);
        assert_eq!(g.fade, fade);
    }

    let mut plan = CompactGlyphPlan::default();
    plan.pack(&out);
    assert_eq!(plan.runs.len(), 1);
    assert_eq!(plan.runs[0].wide_start, 2);
    assert_eq!(plan.runs[0].wide_end, (2 + glyph_count) as u32);
    assert!(!plan.runs[0].unfaded);
}

#[test]
fn composes_nested_opacity_fade_origins_tags_rounded_clip_and_spatial_id() {
    let outer_clip = [0.0, 0.0, 100.0, 100.0];
    let outer_fade = pack_fade([STOP_FADE_BIAS + 20.0, -16.0, 0.0, 16.0], outer_clip, outer_clip);
    let mut outer = Instance::begin_layer(
        [0.0, 0.0, 100.0, 100.0],
        outer_clip,
        LayerSpec {
            opacity: 0.5,
            clip_radius: 12.0,
            clip_curve: ClipCurve::Circular,
            ..LayerSpec::default()
        },
    )
    .with_spatial_id(3);
    outer.fade = [outer_fade[0], outer_fade[1], outer_fade[2], outer.fade[3]];

    // Inner clip cuts inward 5 px on left (inside stops band), 8 px on top (inside linear band),
    // 4 px on bottom (inside smoothstep band), and trims the right edge to 80 (dropping tr/br
    // rounded corners while keeping tl/bl only if matching; here tl/bl are shifted too so all 4
    // outer corners drop).
    let inner_clip = [5.0, 8.0, 80.0, 96.0];
    let inner = Instance::begin_layer(
        [0.0, 0.0, 100.0, 100.0],
        inner_clip,
        LayerSpec { opacity: 0.5, ..LayerSpec::default() },
    );

    let child_inherit = solid_rect([10.0, 10.0, 40.0, 40.0], [1.0, 0.5, 0.0, 1.0], NO_CLIP);
    let child_own_sid =
        solid_rect([10.0, 10.0, 40.0, 40.0], [1.0; 4], NO_CLIP).with_spatial_id(7);

    // Zero-opacity nested scope collapses clip to empty.
    let zero_layer = Instance::begin_layer(
        [0.0, 0.0, 100.0, 100.0],
        NO_CLIP,
        LayerSpec { opacity: 0.0, ..LayerSpec::default() },
    );
    let child_zero = solid_rect([10.0, 10.0, 40.0, 40.0], [1.0; 4], NO_CLIP);

    // Separate child directly inside outer keeping the top-left corner intact for rounded clip.
    let corner_clip = [0.0, 0.0, 60.0, 60.0];
    let child_corner = solid_rect([0.0, 0.0, 60.0, 60.0], [1.0; 4], corner_clip);

    let instances = [
        outer,
        inner,
        child_inherit,
        child_own_sid,
        zero_layer,
        child_zero,
        Instance::end_layer(),
        Instance::end_layer(),
        child_corner,
        Instance::end_layer(),
    ];

    let mut out = Vec::new();
    let mut scopes = Vec::new();
    flatten_layers_into(&instances, [0.0; 2], &mut out, &mut scopes);
    assert_eq!(scopes, vec![(0, 9), (1, 7), (4, 6)]);

    let c = &out[2];
    assert_eq!(c.clip, inner_clip);
    assert_eq!(c.spatial_id(), 3);
    assert!((c.fill[0] - 0.25).abs() < 1e-6);
    assert!((c.fill[3] - 0.25).abs() < 1e-6);
    let (widths, offsets) = unpack_fade(c.fade);
    assert!((widths[0] - 20.0).abs() < 0.05);
    assert_ne!(c.fade[2] & 0x80, 0, "left stops tag must survive inner hard clip");
    assert!((offsets[0] - 0.25).abs() < 0.02);
    assert!((widths[1] - (-16.0)).abs() < 0.05, "top linear sign must survive");
    assert!((offsets[1] - 0.5).abs() < 0.02);
    assert!((widths[3] - 16.0).abs() < 0.05);
    assert!((offsets[3] - 0.25).abs() < 0.02);
    assert_eq!(c.fade[3], 0, "all four trimmed outer corners must clear");

    assert_eq!(out[3].spatial_id(), 7, "non-zero child spatial_id must not be overwritten");

    assert_eq!(out[5].clip, [0.0; 4]);
    assert_eq!(out[5].fade, [0; 4]);
    assert_eq!(out[5].fill, [0.0; 4]);

    let cc = &out[8];
    assert_eq!(cc.clip, corner_clip);
    assert_eq!(unpack_clip_radii(cc.fade[3]), [12.0, 0.0, 0.0, 0.0]);
    assert_eq!(cc.fade[3], pack_clip_radii(corner_clip, [12.0, 0.0, 0.0, 0.0]));
}

#[test]
fn handles_stray_end_and_unclosed_layer_safely() {
    let rect = solid_rect([0.0, 0.0, 50.0, 50.0], [1.0; 4], NO_CLIP);
    let clip = [0.0, 0.0, 20.0, 20.0];
    let layer = Instance::begin_layer([0.0, 0.0, 50.0, 50.0], clip, LayerSpec::default());
    let instances = [Instance::end_layer(), rect, layer, rect];

    let mut out = Vec::new();
    let mut scopes = Vec::new();
    flatten_layers_into(&instances, [0.0; 2], &mut out, &mut scopes);

    assert_eq!(out.len(), 4);
    assert_eq!(scopes, vec![(2, 3)]);
    assert_eq!(out[0].kind(), Some(Kind::Rect));
    assert_eq!(out[0].clip, [0.0; 4]);
    assert_eq!(out[1].clip, NO_CLIP);
    assert_eq!(out[2].kind(), Some(Kind::Rect));
    assert_eq!(out[2].clip, [0.0; 4]);
    assert_eq!(out[3].clip, clip);
}

#[test]
fn reconcile_dirty_spans_expands_headers_and_marks_interior_edits() {
    let scopes = [(0u32, 5u32), (8, 12)];

    let mut dirty = vec![(0..1, SpanImageScan::ProvenNone), (14..16, SpanImageScan::ProvenNone)];
    assert_eq!(
        reconcile_dirty_spans(&mut dirty, &scopes, &scopes, true, true, 16),
        FlatDirtyEffect::Expanded(0),
    );
    assert_eq!(dirty, vec![(0..6, SpanImageScan::Unknown), (14..16, SpanImageScan::ProvenNone)]);

    let mut interior = vec![(2..3, SpanImageScan::ProvenNone)];
    assert_eq!(
        reconcile_dirty_spans(&mut interior, &scopes, &scopes, true, true, 16),
        FlatDirtyEffect::InteriorTouched,
    );
    assert_eq!(interior, vec![(2..3, SpanImageScan::Unknown)]);

    let mut outside = vec![(6..7, SpanImageScan::ProvenNone)];
    assert_eq!(
        reconcile_dirty_spans(&mut outside, &scopes, &scopes, true, true, 16),
        FlatDirtyEffect::None,
    );
    assert_eq!(outside, vec![(6..7, SpanImageScan::ProvenNone)]);

    let mut toggle = Vec::new();
    assert_eq!(
        reconcile_dirty_spans(&mut toggle, &scopes, &[], false, true, 16),
        FlatDirtyEffect::Full,
    );
    assert_eq!(toggle, vec![(0..16, SpanImageScan::Unknown)]);
}

fn sd_rounded_corner(p: [f32; 2], clip: [f32; 4], radii: [f32; 4]) -> f32 {
    let half = [(clip[2] - clip[0]) * 0.5, (clip[3] - clip[1]) * 0.5];
    let local = [p[0] - (clip[0] + half[0]), p[1] - (clip[1] + half[1])];
    let r = if local[0] > 0.0 {
        if local[1] > 0.0 { radii[2] } else { radii[1] }
    } else if local[1] > 0.0 {
        radii[3]
    } else {
        radii[0]
    };
    let min_h = half[0].min(half[1]);
    if r < 0.0 {
        let e = shader_consts::CONTINUOUS_K * (-r).min(min_h);
        let qx = half[0] - local[0].abs();
        let qy = half[1] - local[1].abs();
        let vx = e - qx;
        let vy = e - qy;
        if vx <= 0.0 || vy <= 0.0 {
            return (-qx).max(-qy);
        }
        let u = vy.atan2(vx) * (4.0 / std::f32::consts::PI) - 1.0;
        let u2 = u * u;
        return vx.hypot(vy)
            - e * (1.14602295 + u2 * (-0.37573161 + u2 * (0.30796609 - 0.07724354 * u2)));
    }
    let rc = r.min(min_h);
    let qx = local[0].abs() - half[0] + rc;
    let qy = local[1].abs() - half[1] + rc;
    qx.max(qy).min(0.0) + qx.max(0.0).hypot(qy.max(0.0)) - rc
}

fn flatten_rounded_child(
    outer_clip: [f32; 4],
    outer_r: f32,
    curve: ClipCurve,
    child_clip: [f32; 4],
) -> Instance {
    let layer = Instance::begin_layer(
        [outer_clip[0], outer_clip[1], outer_clip[2] - outer_clip[0], outer_clip[3] - outer_clip[1]],
        outer_clip,
        LayerSpec { clip_radius: outer_r, clip_curve: curve, ..LayerSpec::default() },
    );
    let child = solid_rect(
        [outer_clip[0], outer_clip[1], outer_clip[2] - outer_clip[0], outer_clip[3] - outer_clip[1]],
        [1.0; 4],
        child_clip,
    );
    let (mut out, mut scopes) = (Vec::new(), Vec::new());
    flatten_layers_into(&[layer, child, Instance::end_layer()], [0.0; 2], &mut out, &mut scopes);
    out[1]
}

#[test]
fn compose_clip_radii_inscribed_corners_never_leak_and_round_up() {
    let outer = [0.0, 0.0, 100.0, 100.0];
    for child_clip in [[1.0, 1.0, 99.0, 99.0], [1.0, 0.0, 99.0, 100.0]] {
        let flat = flatten_rounded_child(outer, 20.0, ClipCurve::Circular, child_clip);
        assert_eq!(flat.clip, child_clip);
        let radii = unpack_clip_radii(flat.fade[3]);
        assert!(radii.iter().all(|&r| r >= 19.0), "clip={child_clip:?} radii={radii:?}");
        for yi in 0..=80 {
            for xi in 0..=80 {
                let p = [child_clip[0] + xi as f32 * 0.5, child_clip[1] + yi as f32 * 0.5];
                if sd_rounded_corner(p, child_clip, radii) <= 0.0 {
                    let d_out = sd_rounded_corner(p, outer, [20.0; 4]);
                    assert!(d_out <= 1e-4, "leak at {p:?}: d_out={d_out}, radii={radii:?}");
                }
            }
        }
    }

    // Deeply inset child whose corner sits strictly inside the outer arc drops to 0.
    let deep = flatten_rounded_child(outer, 20.0, ClipCurve::Circular, [15.0, 15.0, 85.0, 85.0]);
    assert_eq!(deep.fade[3], 0);

    // Mixed non-zero corners round UP to `pack_clip_radii`'s 0.5 px (fine) and 2.0 px (coarse) steps.
    let fine = flatten_rounded_child(outer, 20.0, ClipCurve::Circular, [1.3, 0.0, 60.0, 60.0]);
    assert_eq!(unpack_clip_radii(fine.fade[3]), [19.0, 0.0, 0.0, 0.0]);
    let big = [0.0, 0.0, 350.0, 350.0];
    let coarse = flatten_rounded_child(big, 100.0, ClipCurve::Circular, [1.3, 0.0, 220.0, 220.0]);
    assert_eq!(unpack_clip_radii(coarse.fade[3]), [100.0, 0.0, 0.0, 0.0]);

    // Continuous corners divide `rem` back by `CONTINUOUS_K` (no double scaling): `(8.5, 8.5)` is
    // kept on a 1 px inset of `r = -20` while every kept point stays inside the outer curve.
    let cont_clip = [1.0, 1.0, 99.0, 99.0];
    let cont = flatten_rounded_child(outer, 20.0, ClipCurve::Continuous, cont_clip);
    let cont_r = unpack_clip_radii(cont.fade[3]);
    let expected_cont = -((20.0 * shader_consts::CONTINUOUS_K - 1.0) / shader_consts::CONTINUOUS_K);
    assert!(
        cont_r.iter().all(|&r| (r - expected_cont).abs() < 1e-3),
        "expected {expected_cont}, got {cont_r:?}",
    );
    assert!(
        sd_rounded_corner([8.5, 8.5], cont.clip, cont_r) <= 0.0,
        "continuous 1 px inset must not overclip (8.5, 8.5): radii={cont_r:?}",
    );
    for yi in 0..=80 {
        for xi in 0..=80 {
            let p = [cont.clip[0] + xi as f32 * 0.5, cont.clip[1] + yi as f32 * 0.5];
            if sd_rounded_corner(p, cont.clip, cont_r) <= 0.0 {
                let d_out = sd_rounded_corner(p, outer, [-20.0; 4]);
                assert!(d_out <= 1e-4, "continuous leak at {p:?}: d_out={d_out}, radii={cont_r:?}");
            }
        }
    }

    // Tiny corner intersections strictly outside the outer arc collapse to an empty clip.
    for empty_child in [[0.0, 0.0, 4.0, 4.0], [96.0, 96.0, 100.0, 100.0]] {
        let collapsed = flatten_rounded_child(outer, 20.0, ClipCurve::Circular, empty_child);
        assert_eq!(collapsed.clip, [0.0; 4], "expected empty clip for {empty_child:?}");
        assert_eq!(collapsed.fade[3], 0);
    }

    // Partially overlapping tiny corner intersections (both circular and continuous) tighten
    // inward without collapsing, keeping `(7.5, 7.5)` and leaking zero pixels outside the outer SDF.
    for (curve, signed_r) in [(ClipCurve::Circular, 20.0), (ClipCurve::Continuous, -20.0)] {
        let partial = flatten_rounded_child(outer, 20.0, curve, [0.0, 0.0, 8.0, 8.0]);
        let pr = unpack_clip_radii(partial.fade[3]);
        assert!(partial.clip[2] > partial.clip[0] && partial.clip[3] > partial.clip[1], "curve={curve:?} collapsed");
        assert!(
            sd_rounded_corner([7.5, 7.5], partial.clip, pr) <= 0.0,
            "curve={curve:?}: expected (7.5, 7.5) kept in {:?} with {pr:?}",
            partial.clip,
        );
        for yi in 0..=40 {
            for xi in 0..=40 {
                let p = [
                    partial.clip[0] + (partial.clip[2] - partial.clip[0]) * (xi as f32 / 40.0),
                    partial.clip[1] + (partial.clip[3] - partial.clip[1]) * (yi as f32 / 40.0),
                ];
                if sd_rounded_corner(p, partial.clip, pr) <= 0.0 {
                    let d_out = sd_rounded_corner(p, outer, [signed_r; 4]);
                    assert!(d_out <= 1e-4, "curve={curve:?} leak at {p:?}: d_out={d_out}, clip={:?}, radii={pr:?}", partial.clip);
                }
            }
        }
    }

    // Large mixed radii (> 254 px `pack_clip_radii` cap) nudge inward instead of saturating and
    // leaking; uniform insets stay exact without capping at 254 px.
    let huge = [0.0, 0.0, 1000.0, 1000.0];
    let huge_mixed = flatten_rounded_child(huge, 300.0, ClipCurve::Continuous, [0.0, 0.0, 990.0, 1000.0]);
    let hm_r = unpack_clip_radii(huge_mixed.fade[3]);
    assert!(huge_mixed.clip[2] > huge_mixed.clip[0] && huge_mixed.clip[3] > huge_mixed.clip[1]);
    assert!(
        sd_rounded_corner([80.5, 80.5], huge_mixed.clip, hm_r) > 0.0,
        "expected (80.5, 80.5) clipped in {:?} with {hm_r:?}",
        huge_mixed.clip,
    );
    for yi in 0..=100 {
        for xi in 0..=100 {
            let p = [
                huge_mixed.clip[0] + (huge_mixed.clip[2] - huge_mixed.clip[0]) * (xi as f32 / 100.0),
                huge_mixed.clip[1] + (huge_mixed.clip[3] - huge_mixed.clip[1]) * (yi as f32 / 100.0),
            ];
            if sd_rounded_corner(p, huge_mixed.clip, hm_r) <= 0.0 {
                let d_out = sd_rounded_corner(p, huge, [-300.0; 4]);
                assert!(d_out <= 1e-2, "huge mixed leak at {p:?}: d_out={d_out}, clip={:?}, radii={hm_r:?}", huge_mixed.clip);
            }
        }
    }
    let huge_unif = flatten_rounded_child(huge, 300.0, ClipCurve::Continuous, [10.0, 10.0, 990.0, 990.0]);
    assert!(unpack_clip_radii(huge_unif.fade[3]).iter().all(|&r| r < -290.0));
}

#[test]
fn per_layer_fade_stops_match_frame_or_downgrade_to_linear() {
    let origin = [0.0, 0.0, 100.0, 60.0];
    let clip = [5.0, 0.0, 100.0, 60.0];
    let fade = pack_fade([STOP_FADE_BIAS + 20.0, -16.0, 0.0, 14.0], origin, clip);
    let layer_stops = [100.0f32, 200.0];
    let other_stops = [300.0f32, 400.0];
    let mut layer = Instance::begin_layer([0.0, 0.0, 100.0, 60.0], clip, LayerSpec::default())
        .with_fade_stops(layer_stops);
    layer.fade = fade;
    let rect = solid_rect([0.0, 0.0, 100.0, 60.0], [1.0; 4], NO_CLIP);
    let (mut out, mut scopes) = (Vec::new(), Vec::new());

    // Matching frame-wide stops preserve the stop-tagged edge bit-exact.
    flatten_layers_into(&[layer, rect, Instance::end_layer()], layer_stops, &mut out, &mut scopes);
    assert_eq!(out[1].fade, fade);
    assert_ne!(out[1].fade[2] & 0x80, 0);

    // Mismatched (or default [0, 0]) frame-wide stops downgrade stop-tagged edges to linear ramps
    // while preserving normalized origin offset and leaving linear/smoothstep edges untouched.
    for frame_stops in [other_stops, [0.0, 0.0]] {
        flatten_layers_into(&[layer, rect, Instance::end_layer()], frame_stops, &mut out, &mut scopes);
        assert_eq!(out[1].fade[2] & 0x80, 0, "stops tag must clear for {frame_stops:?}");
        let (w, off) = unpack_fade(out[1].fade);
        assert!((w[0] - (-20.0)).abs() < 0.05, "left edge must become linear: {w:?}");
        assert!((off[0] - 0.25).abs() < 0.02, "left origin offset must survive: {off:?}");
        assert!((w[1] - (-16.0)).abs() < 0.05);
        assert_eq!(w[2], 0.0);
        assert!((w[3] - 14.0).abs() < 0.05);
    }

    // Layers without `layer_fade_stops()` keep the stop tag (they target the frame-wide curve).
    let mut plain = Instance::begin_layer([0.0, 0.0, 100.0, 60.0], clip, LayerSpec::default());
    plain.fade = fade;
    flatten_layers_into(&[plain, rect, Instance::end_layer()], other_stops, &mut out, &mut scopes);
    assert_eq!(out[1].fade, fade);

    // Nested: outer keeps frame-wide stop tag on right edge; mismatched inner left downgrades.
    let mut outer = Instance::begin_layer([0.0, 0.0, 100.0, 60.0], origin, LayerSpec::default());
    outer.fade = pack_fade([0.0, 0.0, STOP_FADE_BIAS + 12.0, 0.0], origin, origin);
    flatten_layers_into(
        &[outer, layer, rect, Instance::end_layer(), Instance::end_layer()],
        other_stops,
        &mut out,
        &mut scopes,
    );
    assert_eq!(out[2].fade[2] & 0x80, 0, "mismatched inner left edge must downgrade");
    assert_ne!((out[2].fade[2] >> 16) & 0x80, 0, "outer frame-wide right edge must keep stops tag");

    // Changing `Renderer::fade_stops` across unchanged flattened frames forces a full re-upload.
    let instances = [layer, rect, Instance::end_layer()];
    let mut uploads = Uploads::default();
    uploads.srgb = Some((true, true, layer_stops.map(f32::to_bits)));
    let (mut dirty, mut needs_compact, mut first_dirty) = (Vec::new(), false, 0usize);
    let (mut diff, mut prev_len) = (DiffOutcome::default(), Some(instances.len()));
    sync_flattened_uploads(
        &mut uploads, &instances, layer_stops, false, true, false, true,
        &mut dirty, &mut needs_compact, &mut first_dirty, &mut diff, &mut prev_len,
    );
    assert_ne!(uploads.flat_layers[1].fade[2] & 0x80, 0);

    dirty.clear();
    diff = DiffOutcome::default();
    prev_len = Some(instances.len());
    sync_flattened_uploads(
        &mut uploads, &instances, other_stops, true, true, false, true,
        &mut dirty, &mut needs_compact, &mut first_dirty, &mut diff, &mut prev_len,
    );
    assert_eq!(dirty, vec![(0..3, SpanImageScan::Unknown)]);
    assert!(diff.rebatch && diff.invalidate_occlusion && prev_len.is_none());
    assert_eq!(uploads.flat_layers[1].fade[2] & 0x80, 0);
}

#[test]
fn dropped_layer_effect_classifies_offscreen_only_layers_and_warns_once() {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::{
        WARNED_DROPPED_LAYER_EFFECT, claim_dropped_layer_effect_warning, dropped_layer_effect,
    };
    use crate::{
        Blend, LAYER_DROP_SHADOW_PARAM, LAYER_MASK_PARAM, LAYER_MOTION_BLUR_PARAM,
        LAYER_RENDER_EFFECT_PARAM, LAYER_SCROLL_FADE_BLUR_PARAM, LAYER_SHADER_PARAM,
    };

    let bounds = [0.0, 0.0, 40.0, 40.0];
    let plain = Instance::begin_layer(bounds, [0.0, 0.0, 20.0, 20.0], LayerSpec::default());
    assert_eq!(dropped_layer_effect(&plain), None);

    let faded = Instance::begin_layer(
        bounds,
        NO_CLIP,
        LayerSpec { opacity: 0.5, clip_radius: 6.0, ..LayerSpec::default() },
    );
    assert_eq!(dropped_layer_effect(&faded), None);

    let mut cached = plain;
    cached.params[3] = 1.0;
    cached.radii[3] = 8.0;
    assert_eq!(dropped_layer_effect(&cached), None);

    let mut fade_stops = plain;
    fade_stops.params[3] = crate::instance::LAYER_FADE_STOPS_PARAM;
    assert_eq!(dropped_layer_effect(&fade_stops), None);

    let turned = plain.turned(0.5, [20.0, 20.0]);
    assert_eq!(dropped_layer_effect(&turned), Some("rotation"));
    assert_eq!(
        dropped_layer_effect(&plain.affine([2.0, 0.0, 0.0, 1.0, 0.0, 0.0])),
        Some("affine transform"),
    );
    assert_eq!(
        dropped_layer_effect(&plain.perspective([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0])),
        Some("perspective/3D transform"),
    );
    let blurred = Instance::begin_layer(
        bounds,
        NO_CLIP,
        LayerSpec { blur: 4.0, ..LayerSpec::default() },
    );
    assert_eq!(dropped_layer_effect(&blurred), Some("layer blur"));

    for (param, expected) in [
        (LAYER_MASK_PARAM, "layer mask"),
        (LAYER_SHADER_PARAM, "element shader"),
        (LAYER_MOTION_BLUR_PARAM, "motion blur"),
        (LAYER_SCROLL_FADE_BLUR_PARAM, "scroll-fade blur"),
        (LAYER_DROP_SHADOW_PARAM, "drop shadow"),
        (LAYER_RENDER_EFFECT_PARAM, "render effect"),
    ] {
        let mut tagged = plain;
        tagged.params[3] = param;
        assert_eq!(dropped_layer_effect(&tagged), Some(expected));
    }

    let mut cutout = plain;
    cutout.radii[3] = 8.0;
    assert_eq!(dropped_layer_effect(&cutout), Some("cutout"));

    let additive = Instance::begin_layer(
        bounds,
        NO_CLIP,
        LayerSpec { blend: Blend::PlusLighter, ..LayerSpec::default() },
    );
    assert_eq!(dropped_layer_effect(&additive), Some("blend mode"));
    assert_eq!(dropped_layer_effect(&plain.isolated()), Some("layer isolation"));

    let local_flag = AtomicBool::new(false);
    assert!(claim_dropped_layer_effect_warning(&local_flag));
    assert!(!claim_dropped_layer_effect_warning(&local_flag));

    let child = solid_rect([4.0, 4.0, 10.0, 10.0], [1.0; 4], NO_CLIP);
    let (mut out, mut scopes) = (Vec::new(), Vec::new());
    flatten_layers_into(&[turned, child, Instance::end_layer()], [0.0; 2], &mut out, &mut scopes);
    assert!(WARNED_DROPPED_LAYER_EFFECT.load(Ordering::Relaxed));
    assert_eq!(scopes, vec![(0, 2)]);
}

#[cfg(all(not(target_arch = "wasm32"), feature = "uber-shaders"))]
mod gpu {
    use rune_image::pixels::ImageAtlas;
    use rune_text::Atlas;

    use crate::draw::RunKind;
    use crate::draw::compact_glyph::{MIN_COMPACT_GLYPH_RUN, pipeline, supports_compact_glyphs};
    use crate::instance::{Instance, Kind, LayerSpec, NO_CLIP, pack_fade};
    use crate::layers_core::fx_hooks::with_fx_renderer_hooks_refused;
    use crate::{OFFSCREEN_FORMAT, Offscreen, Renderer, blend_state, dxbc, shader_check, variant};

    use super::{gray_glyph, solid_rect};

    const BLACK_CLEAR: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

    fn test_gpu() -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
        crate::test_gpu::picked_device_and_queue()
    }

    fn pixel_at(pixels: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
        let at = ((y * width + x) * 4) as usize;
        pixels[at..at + 4].try_into().expect("pixel in bounds")
    }

    fn render_and_read(
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        renderer: &Renderer,
        target: &Offscreen,
    ) -> Vec<u8> {
        let mut encoder = device.create_command_encoder(&Default::default());
        renderer.draw(&mut encoder, &target.view, BLACK_CLEAR);
        target.copy(&mut encoder);
        renderer.submit(queue, encoder);
        target.read(device)
    }

    #[test]
    fn offscreen_scroll_fade_layer_flattens_clips_and_updates_on_header_mutation() {
        let Some((device, queue)) = test_gpu() else {
            return;
        };
        with_fx_renderer_hooks_refused(|| {
            let size = (120u32, 120u32);
            let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
            let mut atlas = Atlas::new();

            // Populate image atlas page 0 with bright magenta so any stray `KIND_LAYER` sampling
            // page 0 would bleed visibly into the target.
            let mut images = ImageAtlas::default();
            let magenta: Vec<u8> = [255u8, 0, 255, 255].into_iter().cycle().take(128 * 128 * 4).collect();
            let poison = rune_image::Pixels::from_rgba(128, 128, magenta);
            assert!(images.place(&poison, [128.0, 128.0]).is_some());
            renderer.upload_images(&device, &queue, &mut images);

            write_glyph_tile(&queue, &mut renderer, &[255u8; 8 * 8]);
            let (_, mut instances) = make_scroll_fade_scene();

            let target = Offscreen::new(&device, size.0, size.1);
            renderer.note_first_frame_submitted();
            renderer.prepare_ui(&device, &queue, &mut atlas, &instances, size);
            if renderer.compact_glyphs.is_building() {
                renderer.wait_compact_glyphs();
                renderer.prepare_ui(&device, &queue, &mut atlas, &instances, size);
            }
            if supports_compact_glyphs(&device) {
                assert!(renderer.compact_glyphs.is_active(), "expected compact glyph pipeline active");
            }
            assert_eq!(
                renderer.last_instances().and_then(|s| s.first()).and_then(Instance::kind),
                Some(Kind::Layer),
                "raw baseline must retain Kind::Layer for Damage and held_instances",
            );

            let frame1 = render_and_read(&device, &queue, &renderer, &target);
            let f1_glyph = pixel_at(&frame1, size.0, 15, 10);
            let f1_rect = pixel_at(&frame1, size.0, 80, 20);
            let f1_fade_mid = pixel_at(&frame1, size.0, 80, 52);
            let f1_fade_low = pixel_at(&frame1, size.0, 80, 58);
            let f1_glyph_fade = pixel_at(&frame1, size.0, 15, 52);
            assert!(f1_glyph[0] == 0 && f1_glyph[1] >= 240, "f1 glyph={f1_glyph:?}");
            assert!(f1_rect[0] == 0 && f1_rect[1] == 0 && f1_rect[2] >= 240, "f1 rect={f1_rect:?}");
            assert!(
                f1_fade_mid[2] > 20 && f1_fade_mid[2] < 235 && f1_fade_mid[0] == 0,
                "f1 rect mid-fade={f1_fade_mid:?}",
            );
            assert!(f1_fade_low[2] < f1_fade_mid[2], "f1 rect fade must decay toward clip edge");
            assert!(
                f1_glyph_fade[1] > 20 && f1_glyph_fade[1] < f1_glyph[1] && f1_glyph_fade[0] == 0,
                "f1 glyph mid-fade={f1_glyph_fade:?}",
            );
            for y in 62..size.1 {
                for x in [15u32, 60, 100] {
                    let px = pixel_at(&frame1, size.0, x, y);
                    assert_eq!([px[0], px[1], px[2]], [0, 0, 0], "leak at ({x}, {y})={px:?}");
                }
            }

            // Frame 2: mutate ONLY instances[0] (layer clip, fade, and opacity); keep 1.. identical.
            let clip2 = [0.0, 0.0, 120.0, 32.0];
            instances[0].clip = clip2;
            instances[0].fade = pack_fade([0.0, 0.0, 0.0, 8.0], clip2, clip2);
            instances[0].fill[3] = 0.5;
            renderer.prepare_ui(&device, &queue, &mut atlas, &instances, size);

            let frame2 = render_and_read(&device, &queue, &renderer, &target);
            let f2_glyph = pixel_at(&frame2, size.0, 15, 10);
            let f2_rect = pixel_at(&frame2, size.0, 80, 20);
            let f2_fade = pixel_at(&frame2, size.0, 80, 28);
            assert!(
                f2_rect[0] == 0 && f2_rect[1] == 0 && f2_rect[2] > 80 && f2_rect[2] < 175,
                "f2 rect opacity should halve: {f2_rect:?}",
            );
            assert!(
                f2_glyph[0] == 0 && f2_glyph[1] > 80 && f2_glyph[1] < f1_glyph[1],
                "f2 compacted glyph opacity should halve: {f2_glyph:?}",
            );
            assert!(
                f2_fade[2] > 5 && f2_fade[2] < f2_rect[2],
                "f2 rect should fade near updated clip edge: {f2_fade:?}",
            );
            for y in 34..size.1 {
                for x in [15u32, 80] {
                    let px = pixel_at(&frame2, size.0, x, y);
                    assert_eq!([px[0], px[1], px[2]], [0, 0, 0], "f2 leak at ({x}, {y})={px:?}");
                }
            }
        });
    }

    fn write_glyph_tile(queue: &rune_gpu::Queue, renderer: &mut Renderer, tile: &[u8; 64]) {
        queue.write_texture(
            rune_gpu::TexelCopyTextureInfo {
                texture: renderer.atlas.as_ref(),
                mip_level: 0,
                origin: rune_gpu::Origin3d { x: 0, y: 0, z: 0 },
                aspect: rune_gpu::TextureAspect::All,
            },
            tile,
            rune_gpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(8),
                rows_per_image: Some(8),
            },
            rune_gpu::Extent3d { width: 8, height: 8, depth_or_array_layers: 1 },
        );
        renderer.uploads.note_external_atlas_rows(0, 8);
    }

    fn make_scroll_fade_scene() -> (usize, Vec<Instance>) {
        let clip1 = [0.0, 0.0, 120.0, 60.0];
        let mut layer =
            Instance::begin_layer([0.0, 0.0, 120.0, 110.0], clip1, LayerSpec::default());
        layer.fade = pack_fade([0.0, 0.0, 0.0, 14.0], clip1, clip1);
        let glyph_count = MIN_COMPACT_GLYPH_RUN + 2;
        let mut instances = Vec::with_capacity(glyph_count + 3);
        instances.push(layer);
        instances.push(solid_rect([0.0, 0.0, 120.0, 110.0], [0.0, 0.0, 1.0, 1.0], NO_CLIP));
        for i in 0..glyph_count {
            instances.push(gray_glyph(
                [12.0, 8.0 + (i as f32) * 10.0, 8.0, 6.0],
                [0.0, 1.0, 0.0, 1.0],
                NO_CLIP,
            ));
        }
        instances.push(Instance::end_layer());
        (glyph_count, instances)
    }

    /// Exercises the `Uber::FlatCore` flattening trigger and the real compiled `rect_fast.wgsl`
    /// and `glyph_compact_unfaded.wgsl` shaders. (`with_uber_shaders_refused` makes `try_new`
    /// return `Err(ShaderErrorKind::Rejected)`, and both `pipelines.rs`'s `Uber::FlatCore` boot
    /// and `draw.rs`'s `flat_shadows::draw_wide_flat_run` branch are gated on
    /// `not(any(feature = "uber-shaders", test))`, so `cfg(test)` excludes `draw_wide_flat_run` —
    /// which only executes in a `--no-default-features` non-test build. Switching `renderer.uber`,
    /// `renderer.pipeline`, and `cg.pipeline` exercises the compiled flat-core shaders while the
    /// `cg.wide_skipped` and `renderer.kinds` assertions verify no glyphs remain on the wide path.)
    #[test]
    fn flat_core_scroll_fade_layer_renders_glyphs_clips_and_updates() {
        let Some((device, queue)) = test_gpu() else {
            return;
        };
        if !supports_compact_glyphs(&device) {
            return;
        }
        let size = (120u32, 120u32);
        let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
        let rect_fast = shader_check::checked_sync(&device, || {
            let sh = dxbc::Shaders::from_flat_wgsl(
                &device,
                Some("flat-core rect fast test"),
                variant::rect_fast_wgsl(),
            );
            Renderer::pipeline_with(
                &device,
                &renderer.layout,
                &sh,
                OFFSCREEN_FORMAT,
                "vs",
                "flat-core rect fast test",
                blend_state(rune_core::Blend::SourceOver),
            )
        })
        .expect("rect_fast pipeline");
        renderer.uber = variant::Uber::FlatCore;
        renderer.pipeline = rect_fast;
        renderer.pinned = None;

        // Left half lit (255), right half transparent (0) so pixel assertions prove glyphs draw
        // through the compact glyph atlas pipeline rather than as solid wide rectangles.
        let half_tile: [u8; 64] = std::array::from_fn(|i| if (i % 8) < 4 { 255 } else { 0 });
        write_glyph_tile(&queue, &mut renderer, &half_tile);

        let mut atlas = Atlas::new();
        atlas.lcd = false;
        atlas.lcd_wanted = false;
        let (glyph_count, mut instances) = make_scroll_fade_scene();
        let target = Offscreen::new(&device, size.0, size.1);

        renderer.note_first_frame_submitted();
        renderer.prepare_ui(&device, &queue, &mut atlas, &instances, size);
        if renderer.compact_glyphs.is_building() {
            renderer.wait_compact_glyphs();
            renderer.prepare_ui(&device, &queue, &mut atlas, &instances, size);
        }
        let unfaded = renderer
            .compact_glyphs
            .active()
            .and_then(|cg| cg.unfaded_pipeline.clone())
            .or_else(|| {
                pipeline::compile_unfaded_wgsl_now(&device, &renderer.bind_layout, OFFSCREEN_FORMAT)
            })
            .expect("glyph_compact_unfaded pipeline");
        let glyph_end = (2 + glyph_count) as u32;
        {
            let cg = renderer.compact_glyphs.active_mut().expect("compact glyphs active");
            cg.pipeline = unfaded;
            assert_eq!(cg.plan.runs.len(), 1);
            assert_eq!((cg.plan.runs[0].wide_start, cg.plan.runs[0].wide_end), (2, glyph_end));
            assert!(!cg.plan.runs[0].unfaded);
            assert_eq!(cg.wide_skipped, vec![2..glyph_end]);
        }
        assert_eq!(renderer.kinds[0], RunKind::RectFast);
        assert_eq!(renderer.kinds[1], RunKind::RectLarge);
        assert_eq!(renderer.kinds[glyph_end as usize], RunKind::RectFast);
        renderer.pinned = None;

        let frame1 = render_and_read(&device, &queue, &renderer, &target);
        let f1_lit = pixel_at(&frame1, size.0, 13, 10);
        let f1_unlit = pixel_at(&frame1, size.0, 17, 10);
        let f1_rect = pixel_at(&frame1, size.0, 80, 20);
        let f1_rect_band = pixel_at(&frame1, size.0, 80, 52);
        let f1_glyph_band = pixel_at(&frame1, size.0, 13, 52);
        assert!(f1_lit[0] == 0 && f1_lit[1] >= 240, "flat-core glyph lit={f1_lit:?}");
        assert!(
            f1_unlit[0] == 0 && f1_unlit[1] == 0 && f1_unlit[2] >= 240,
            "flat-core glyph unlit half should show blue rect: {f1_unlit:?}",
        );
        assert!(f1_rect[0] == 0 && f1_rect[1] == 0 && f1_rect[2] >= 240, "f1 rect={f1_rect:?}");
        // Both `rect_fast` and `glyph_compact_unfaded` ignore soft `fade` and enforce hard `clip`.
        assert!(
            f1_rect_band[0] == 0 && f1_rect_band[1] == 0 && f1_rect_band[2] >= 240,
            "flat-core rect ignores soft fade: {f1_rect_band:?}",
        );
        assert!(
            f1_glyph_band[0] == 0 && f1_glyph_band[1] >= 240,
            "flat-core glyph ignores soft fade: {f1_glyph_band:?}",
        );
        for y in 60..size.1 {
            for x in [13u32, 60, 100] {
                let px = pixel_at(&frame1, size.0, x, y);
                assert_eq!([px[0], px[1], px[2]], [0, 0, 0], "flat-core leak at ({x}, {y})={px:?}");
            }
        }

        // Frame 2: mutate ONLY instances[0] (clip, fade, opacity); keep 1.. byte-identical.
        let clip2 = [0.0, 0.0, 120.0, 32.0];
        instances[0].clip = clip2;
        instances[0].fade = pack_fade([0.0, 0.0, 0.0, 8.0], clip2, clip2);
        instances[0].fill[3] = 0.5;
        renderer.prepare_ui(&device, &queue, &mut atlas, &instances, size);
        let cg = renderer.compact_glyphs.active().expect("compact glyphs stay active");
        assert_eq!(cg.wide_skipped, vec![2..glyph_end]);
        renderer.pinned = None;

        let frame2 = render_and_read(&device, &queue, &renderer, &target);
        let f2_rect = pixel_at(&frame2, size.0, 80, 20);
        let f2_lit = pixel_at(&frame2, size.0, 13, 10);
        let f2_band = pixel_at(&frame2, size.0, 80, 28);
        assert!(
            f2_rect[0] == 0 && f2_rect[1] == 0 && f2_rect[2] > 80 && f2_rect[2] < 175,
            "flat-core f2 rect opacity should halve: {f2_rect:?}",
        );
        assert!(
            f2_lit[0] == 0 && f2_lit[1] > 80 && f2_lit[1] < f1_lit[1],
            "flat-core f2 compacted glyph opacity should halve: {f2_lit:?}",
        );
        assert!(
            f2_band[0] == 0 && f2_band[1] == 0 && f2_band[2] > 80 && f2_band[2] < 175,
            "flat-core f2 rect stays unfaded at halved opacity: {f2_band:?}",
        );
        for y in 32..size.1 {
            for x in [13u32, 80] {
                let px = pixel_at(&frame2, size.0, x, y);
                assert_eq!([px[0], px[1], px[2]], [0, 0, 0], "flat-core f2 leak at ({x}, {y})={px:?}");
            }
        }
    }
}
